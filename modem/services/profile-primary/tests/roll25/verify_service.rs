//! No system or user bus. Use an isolated, unowned Unix test endpoint.
//! Dispatch is a direct call with empty string arguments. Nothing is sent.
use super::*;
use crate::source::verify_source::fixture;

fn connection() -> Connection {
    let tmp = std::env::var("TMPDIR").unwrap();
    let socket = std::env::var("ROLL25_TEST_SOCKET").unwrap();
    assert!(tmp.starts_with("/home/"));
    assert!(socket.starts_with(&format!("{tmp}/")));
    assert!(!socket.contains([';', ',', '=']));
    assert!(!socket.contains(".."));
    Connection::new_address(&format!("unix:path={socket}")).unwrap()
}

#[test]
fn verify_invoke() {
    let c = connection();
    for method in ["EnablePin", "ChangePin", "SendPin", "SendPuk"] {
        for (lock, label) in [(1, "READY"), (2, "PIN_REQUIRED"), (4, "PUK_REQUIRED")] {
            let radio = fixture(label, 3).unwrap();
            assert_eq!(radio.unwrap().unlock, lock);
            let mut m = Manager::new(&c, 0, None, None).unwrap();
            m.update([radio, None], false).unwrap();
            assert!(!m.work.enabled() && m.data.is_none());
            for busy in [0, 1] {
                let request = Message::new_method_call(MM, sim(Slot::One), SIM, method).unwrap();
                let mut request = match method {
                    "SendPin" => request.append1(""),
                    "EnablePin" => request.append2("", false),
                    _ => request.append2("", ""),
                };
                request.set_serial(1);
                assert!(!Manager::mutating(&request));
                assert!(!Manager::sensitive(&request));
                let error = m.reply(&request).err().unwrap();
                let name = error.errorname().rsplit('.').next().unwrap();
                assert_eq!(name, "Unsupported");
                assert!(m.pending.is_empty());
                println!("R25\tinvoke\t{method}.{lock}.{busy}\t{name}\terror={},unlock={lock},pending={},reader_only=true,busy_field=absent",error.errorname(),m.pending.len());
            }
        }
    }
}

#[test]
fn verify_visibility() {
    let c = connection();
    for label in [
        "CARD_NOT_PRESENT",
        "CARD_ERROR",
        "PIN_REQUIRED",
        "PUK_REQUIRED",
        "SIM_LOCK_REQUIRED",
        "NO_REPORT",
        "INSIDE_PF_ERROR",
    ] {
        let mut manager = Manager::new(&c, 0, None, None).unwrap();
        let (mut trace, mut detail) = (vec![], vec![]);
        for (index, status) in ["READY", label, "READY"].into_iter().enumerate() {
            let event = if status == "NO_REPORT" {
                0
            } else {
                index as u32 + 3
            };
            let radio = fixture(status, event).unwrap();
            manager.update([radio, None], false).unwrap();
            assert!(!manager.work.enabled());
            let sim_view = manager.discover(&sim(Slot::One)).ok().map(|(i, _)| i);
            let modem_view = manager.discover(&modem(Slot::One)).ok().map(|(i, _)| i);
            let active = sim_view
                .as_ref()
                .and_then(|i| i[SIM]["Active"].0.as_any().downcast_ref::<bool>())
                .copied()
                .unwrap_or(false);
            let has_link = modem_view.as_ref().is_some_and(|i| {
                let path = i[MODEM]["Sim"]
                    .0
                    .as_any()
                    .downcast_ref::<ObjectPath>()
                    .unwrap();
                let paths = i[MODEM]["SimSlots"]
                    .0
                    .as_any()
                    .downcast_ref::<Vec<ObjectPath>>()
                    .unwrap();
                path == &sim(Slot::One) && paths.as_slice() == [sim(Slot::One)]
            });
            assert_eq!(
                manager.snapshot().0.contains_key(&modem(Slot::One)),
                radio.is_some_and(|r| r.status.unlocked())
            );
            trace.push(format!(
                "{}{}{}{}",
                u8::from(modem_view.is_some()),
                u8::from(sim_view.is_some()),
                u8::from(active),
                u8::from(has_link)
            ));
            let line = manager.backend.line(Slot::One);
            detail.push(format!("label={status},generation={},state={:?},active={active},link={has_link},modem={},sim={}",line.owner.generation,line.state,modem_view.is_some(),sim_view.is_some()));
        }
        println!(
            "R25\tvisibility\t{label}\t{}\t{}",
            trace.join("|"),
            detail.join("|")
        );
    }
}
