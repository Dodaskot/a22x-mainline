//! Reply headers must still identify the original oFono invocation.
use dbus::{Message, MessageType};

pub(super) fn outcome(mut message: Message, client: &str, serial: u32) -> &'static str {
    assert_eq!(message.destination().as_deref(), Some(client));
    assert_eq!(message.get_reply_serial(), Some(serial));
    if message.msg_type() == MessageType::MethodReturn {
        return "ok";
    }
    assert_eq!(message.msg_type(), MessageType::Error);
    match message.as_result().unwrap_err().name() {
        Some("org.ofono.Error.Failed") => "Failed",
        Some("org.ofono.Error.NotAvailable") => "NotAvailable",
        Some("org.ofono.Error.Terminated") => "Terminated",
        Some("org.ofono.Error.Timedout") => "Timedout",
        _ => panic!("unrecognised oFono status"),
    }
}

pub(super) fn refusal(owner: &str, serial: u32) -> Message {
    let mut call =
        Message::new_method_call(owner, "/", "org.a22x.ModemAuthority1", "Invoke").unwrap();
    call.set_serial(serial);
    let mut error = dbus::MethodErr::from((
        "org.freedesktop.ModemManager1.Error.Core.Failed",
        "synthetic",
    ))
    .to_message(&call);
    error.set_sender(Some(owner.to_owned().into()));
    error
}
