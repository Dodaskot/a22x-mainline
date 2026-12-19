//! Public diagnostics for already admitted Send invocations. Payloads and
//! caller-controlled text are never interpolated into an error.
use super::{self as api, ObjectPath, EXT, MM, SMS};
use a22x_telephony::Error;
use dbus::{Message, MethodErr};

pub(crate) fn send(request: &Message) -> bool {
    match (request.interface().as_deref(), request.member().as_deref()) {
        (Some(SMS), Some("Send")) => true,
        (Some(EXT), Some("Invoke")) => request
            .read4::<ObjectPath, u64, ObjectPath, &str>()
            .is_ok_and(|(_, _, _, method)| method == "Send"),
        _ => false,
    }
}

/// A retired owner cannot release a success or a private response body.
/// Preserve the fixed no-retry diagnostic for a Send that may have left
/// the device, including a receipt whose grant expired before publication.
pub(crate) fn withdrawn_error(request: &Message, result: Result<api::Response, Error>) -> Error {
    match result {
        Err(error @ (Error::Aborted | Error::Timeout)) if send(request) => error,
        Ok(api::Response::SmsSent { .. }) if send(request) => Error::Aborted,
        _ => Error::WrongState,
    }
}

pub(crate) fn reply(
    request: &Message,
    result: Result<api::Response, Error>,
) -> Result<Message, MethodErr> {
    let Err(error) = result else {
        return api::reply(request, result);
    };
    if send(request) {
        Err((
            format!("{MM}.Error.Core.{}", error.mm()),
            a22x_sms_core::failure_message(error),
        )
            .into())
    } else {
        api::reply(request, Err(error))
    }
}

#[cfg(test)]
pub(crate) fn fixture_id(owner: api::Binding) -> api::Id {
    use a22x_telephony::subscription::{Line, LineState};
    let mut backend = api::Backend::new(std::num::NonZeroU32::MIN);
    backend
        .update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    backend
        .draft_sms(owner, "00".into(), "x".into(), Default::default())
        .unwrap()
}

#[test]
fn sent_keeps_the_direct_and_wrapped_reply_signatures() {
    use crate::bus::{modem, ROOT};
    use a22x_telephony::subscription::Slot;
    use dbus::arg::{ArgType, Variant};
    for slot in Slot::ALL {
        let id = fixture_id(api::Binding {
            slot,
            generation: 7,
        });
        let target = api::child(id, api::State::Sms(api::SmsState::Sent));
        let direct = Message::new_method_call(MM, target.clone(), SMS, "Send").unwrap();
        let wrapped = Message::new_method_call(MM, ROOT, EXT, "Invoke")
            .unwrap()
            .append3(modem(slot), 7u64, target)
            .append2("Send", Vec::<Variant<String>>::new());
        for mut request in [direct, wrapped] {
            request.set_serial(218);
            assert!(send(&request));
            let response =
                reply(&request, Ok(api::Response::SmsSent { id, reference: 0 })).unwrap();
            assert_eq!(response.get_reply_serial(), Some(218));
            if request.interface().as_deref() == Some(EXT) {
                assert_eq!(&*response.iter_init().signature(), "av");
                assert!(response.read1::<Vec<Variant<String>>>().unwrap().is_empty());
            } else {
                assert_eq!(response.iter_init().arg_type(), ArgType::Invalid);
            }
        }
    }
}
