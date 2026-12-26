//! Standard MM child-property dictionary.
use super::{value, Props, CALL, SMS};
use a22x_telephony::backend::{Direction, Object, State};
use dbus::arg::Variant;

pub fn mm_child(object: &Object) -> (&'static str, Props) {
    let outgoing = object.direction == Direction::Outgoing;
    let direction = if outgoing { 2 } else { 1 };
    let number = object.number.clone();
    match object.state {
        State::Call(state, reason) => (
            CALL,
            super::properties! {
                "State"=>state.mm(), "StateReason"=>reason as i32, "Direction"=>direction,
                "Number"=>number,"Multiparty"=>false,"AudioPort"=>"".to_owned(),"AudioFormat"=>Props::new()
            },
        ),
        State::Sms(state) => {
            let mut fields = super::properties! {
                "State"=>state.mm(), "PduType"=>direction as u32, "Number"=>number,
                "Text"=>object.text.clone().unwrap_or_default(), "Data"=>Vec::<u8>::new(),
                "SMSC"=>"".to_owned(), "Validity"=>object.sms_options.validity().map_or((0u32,Variant(0u32)),|v|(1u32,Variant(v))), "Class"=>object.sms_class.map_or(-1i32, i32::from), "TeleserviceId"=>0u32,
                "ServiceCategory"=>0u32, "DeliveryReportRequest"=>object.sms_options.delivery_report_request, "MessageReference"=>u32::from(object.sms_reference.unwrap_or(0)),
                "Timestamp"=>"".to_owned(), "DischargeTimestamp"=>"".to_owned(), "DeliveryState"=>object.delivery_status.map_or(0x100u32, u32::from), "Storage"=>0u32
            };
            // Only on a replacing SMS: without it nothing changes.
            if let Some(kind) = object.sms_replace {
                fields.insert("A22xReplaceType".into(), super::value(u32::from(kind)));
            }
            if object.sms_report {
                // TS 23.040 status report: MM_SMS_PDU_TYPE_STATUS_REPORT.
                fields.insert("PduType".into(), value(3u32));
                fields.insert(
                    "MessageReference".into(),
                    value(u32::from(object.sms_reference.unwrap_or(0))),
                );
            }
            (SMS, fields)
        }
    }
}
