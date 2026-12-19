//! Standard MM message fields shared by both adapters.
use super::Props;
use a22x_telephony::{backend::SmsOptions, Error};
use dbus::arg::ArgType;

pub fn sms_text(params: &Props) -> Result<String, Error> {
    let text = params
        .get("text")
        .map(|_| field(params, "text"))
        .transpose()?;
    // libmm-glib normalizes a zero-length byte array to absent. Some Qt
    // clients include that array in every text-only Create dictionary.
    if let Some(data) = params.get("data") {
        if &*data.0.signature() != "ay" {
            return Err(Error::InvalidArgs);
        }
        let mut bytes = data.0.as_iter().ok_or(Error::InvalidArgs)?;
        if bytes.next().is_some() {
            return Err(if text.as_ref().is_some_and(|s| !s.is_empty()) {
                Error::InvalidArgs
            } else {
                Error::Unsupported
            });
        }
    }
    let text = text.ok_or(Error::InvalidArgs)?;
    if text.is_empty() || text.chars().count() > a22x_telephony::sms_submit::MAX_CHARACTERS {
        return Err(Error::InvalidArgs);
    }
    Ok(text)
}

pub fn sms_options(params: &Props) -> Result<SmsOptions, Error> {
    let report = match params.get("delivery-report-request") {
        Some(v) => {
            *v.0.as_any()
                .downcast_ref::<bool>()
                .ok_or(Error::InvalidArgs)?
        }
        None => false,
    };
    let minutes = if let Some(validity) = params.get("validity") {
        if &*validity.0.signature() != "(uv)" {
            return Err(Error::InvalidArgs);
        }
        let mut fields = validity.0.as_iter().ok_or(Error::InvalidArgs)?;
        let kind = fields
            .next()
            .and_then(|v| v.as_u64())
            .ok_or(Error::InvalidArgs)?;
        if kind > 1 {
            return Err(Error::Unsupported);
        }
        let mut data = fields
            .next()
            .and_then(|v| v.as_iter())
            .ok_or(Error::InvalidArgs)?;
        let inner = data.next().ok_or(Error::InvalidArgs)?;
        if inner.arg_type() != ArgType::UInt32 {
            return Err(Error::InvalidArgs);
        }
        let duration = u32::try_from(inner.as_u64().ok_or(Error::InvalidArgs)?)
            .map_err(|_| Error::InvalidArgs)?;
        match (kind, duration) {
            (0, 0) => None,
            (1, minutes) => Some(minutes),
            _ => return Err(Error::InvalidArgs),
        }
    } else {
        None
    };
    SmsOptions::new(minutes, report)
}

pub fn field(params: &Props, key: &str) -> Result<String, Error> {
    let v = params.get(key).ok_or(Error::InvalidArgs)?;
    if v.0.arg_type() != ArgType::String {
        return Err(Error::InvalidArgs);
    }
    Ok(v.0.as_str().ok_or(Error::InvalidArgs)?.to_owned())
}
