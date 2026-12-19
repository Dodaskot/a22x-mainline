//! Standard MM status and read-only D-Bus property handlers.
use super::contract::*;
use a22x_telephony::Error;
use dbus::{Message, MethodErr};

/// Simple.Status uses unsigned state while Modem.State is signed. Derive
/// every field from this modem's interface set, never from another line.
pub fn simple_status(mut fields: Interfaces) -> Result<Props, Error> {
    let mut modem = fields.remove(MODEM).ok_or(Error::Protocol)?;
    let state = modem
        .remove("State")
        .and_then(|v| v.0.as_any().downcast_ref::<i32>().copied())
        .ok_or(Error::Protocol)?;
    let mut values = Props::from([("state".to_owned(), value(state as u32))]);
    if state >= 8 {
        for (src, key) in [
            ("SignalQuality", "signal-quality"),
            ("AccessTechnologies", "access-technologies"),
            ("CurrentBands", "current-bands"),
        ] {
            if let Some(v) = modem.remove(src) {
                if src != "CurrentBands" || v.0.as_iter().is_some_and(|mut i| i.next().is_some()) {
                    values.insert(key.into(), v);
                }
            }
        }
        if let Some(mut net) = fields.remove(REG) {
            for (src, key) in [
                ("RegistrationState", "m3gpp-registration-state"),
                ("OperatorName", "m3gpp-operator-name"),
                ("OperatorCode", "m3gpp-operator-code"),
            ] {
                if let Some(v) = net.remove(src) {
                    if src == "RegistrationState" || v.0.as_str().is_some_and(|s| !s.is_empty()) {
                        values.insert(key.into(), v);
                    }
                }
            }
        }
    }
    Ok(values)
}

pub fn property(request: &Message, member: &str, mut fields: Interfaces) -> Reply {
    let name = request.read1::<String>().map_err(|_| invalid())?;
    let mut props = fields
        .remove(&name)
        .ok_or_else(|| MethodErr::no_interface(&name))?;
    if member == "GetAll" {
        return Ok(request.method_return().append1(props));
    }
    let (_, key) = request.read2::<String, String>().map_err(|_| invalid())?;
    let item = props
        .remove(&key)
        .ok_or_else(|| MethodErr::no_property(&key))?;
    if member == "Set" {
        return Err(MethodErr::ro_property(&key));
    }
    Ok(request.method_return().append1(item))
}
