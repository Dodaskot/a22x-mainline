// SPDX-License-Identifier: GPL-2.0-or-later
//! Observe the actual Manager dispatch on the existing isolated startup bus.
use super::*;
use crate::{mm_wait, ownership, startup_tests, transport::Configuration};
use a22x_telephony::backend::CallState;
use std::{
    fs,
    io::ErrorKind,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        net::UnixDatagram,
    },
};

fn exchange(
    bus: &startup_tests::Fixture,
    manager: &mut Manager<'_>,
    mut call: Message,
    mutating: bool,
) -> Result<Message> {
    call.set_auto_start(false);
    let serial = bus.observer.send(call).map_err(|_| "private observer")?;
    bus.observer.channel().flush();
    let until = mm_wait::Deadline::after(|| Duration::from_secs(3))?;
    let next = |conn: &Connection| -> Result<Message> {
        while !until.due()? {
            let (msg, _) = mm_wait::wait(conn.channel(), until, &[])?;
            let msg = msg.ok_or("private bus timeout")?;
            if msg.msg_type() != MessageType::Signal {
                return Ok(msg);
            }
        }
        Err("private deadline".into())
    };
    let request = next(&bus.owner)?;
    assert_eq!(request.get_serial(), Some(serial));
    assert!(Manager::sensitive(&request));
    assert_eq!(Manager::mutating(&request), mutating);
    manager.accept(request)?;
    bus.owner.channel().flush();
    let reply = next(&bus.observer)?;
    assert_eq!(reply.get_reply_serial(), Some(serial));
    assert_eq!(reply.sender().as_deref(), Some(&*bus.owner.unique_name()));
    Ok(reply)
}

#[test]
fn decisions_require_a_published_child_on_the_same_live_line() -> Result<()> {
    let bus = startup_tests::Fixture::new()?;
    let root = std::env::temp_dir().join(format!("incoming-policy-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let socket = root.join("peer.sock");
    let peer = UnixDatagram::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    peer.set_nonblocking(true)?;
    let mut m = Manager::new(
        &bus.owner,
        fs::metadata(&root)?.uid(),
        Some(Configuration::Datagram(&root)),
        None,
        41_333_789_012,
    )?;
    m.update(startup_tests::ready(), false)?;
    let method =
        |name| Message::new_method_call(&*bus.owner.unique_name(), ROOT, EXT, name).unwrap();
    let read = || method("GetIncomingRules").append2(ObjectPath::from(ROOT), 0u64);
    assert_eq!(
        exchange(&bus, &mut m, read(), false)?.msg_type(),
        MessageType::Error
    );
    ownership::claim(&bus.owner, &[MM], None)?;
    let global = exchange(&bus, &mut m, read(), false)?;
    let revision = global.read1::<u64>()?;
    let set = method("SetIncomingRule")
        .append3(ObjectPath::from(ROOT), 0u64, revision)
        .append1(("address", "Maple", "silence", "filter"));
    let revision = exchange(&bus, &mut m, set, true)?.read1::<u64>()?;
    let epochs = m.generations();
    let set = method("SetIncomingRule")
        .append3(modem(Slot::Two), epochs[1], revision)
        .append1(("address", "Maple", "ring", "notify"));
    assert!(exchange(&bus, &mut m, set, true)?.read1::<u64>()? > revision);
    for slot in Slot::ALL {
        let lane = slot as usize;
        let owner = m.backend.line(slot).owner;
        let call = m.backend.incoming(owner, 1, "Maple".into(), None).unwrap();
        let sms = m
            .backend
            .incoming(owner, 1, "Maple".into(), Some("Листя".into()))
            .unwrap();
        let query = |index: usize, path: ObjectPath| {
            method("GetIncomingDecision").append3(modem(Slot::ALL[index]), epochs[index], path)
        };
        for (id, values) in [(call, ["silence", "ring"]), (sms, ["filter", "notify"])] {
            let object = m.backend.object(id).unwrap();
            let path = child(id, object.state);
            assert!(m.discover(&path).is_ok());
            let wrong = exchange(&bus, &mut m, query(1 - lane, path.clone()), false)?;
            assert_eq!(wrong.msg_type(), MessageType::Error);
            for _ in 0..2 {
                let view = exchange(&bus, &mut m, query(lane, path.clone()), false)?;
                assert!(view.read1::<&str>()? == values[lane]);
            }
            // Read-only clients cannot spend another client's alert.
            assert!(m.backend.take_incoming_alert(owner, id).unwrap().is_some());
            assert!(m.backend.take_incoming_alert(owner, id).unwrap().is_none());
        }
        m.backend
            .call_progress(owner, call, CallState::Ended)
            .unwrap();
        let end = child(call, m.backend.object(call).unwrap().state);
        assert_eq!(
            exchange(&bus, &mut m, query(lane, end), false)?.msg_type(),
            MessageType::Error
        );
        assert!(m.backend.object(sms).unwrap().text.is_some());
        let revision = exchange(&bus, &mut m, read(), false)?.read1::<u64>()?;
        let source = if lane == 0 { call } else { sms };
        let path = child(source, m.backend.object(source).unwrap().state);
        let history = |index: usize, peer: &'static str| {
            method("SetIncomingRuleFromItem")
                .append3(modem(Slot::ALL[index]), epochs[index], revision)
                .append1((path.clone(), peer, "reject", "filter"))
        };
        assert_eq!(
            exchange(&bus, &mut m, history(lane, "Birch"), true)?.msg_type(),
            MessageType::Error
        );
        assert_eq!(
            exchange(&bus, &mut m, history(1 - lane, "Maple"), true)?.msg_type(),
            MessageType::Error
        );
        assert!(exchange(&bus, &mut m, history(lane, "Maple"), true)?.read1::<u64>()? > revision);
        let another = m.backend.incoming(owner, 2, "Maple".into(), None).unwrap();
        let now = child(another, m.backend.object(another).unwrap().state);
        let decision = exchange(&bus, &mut m, query(lane, now), false)?;
        assert!(decision.read1::<&str>()? == "reject");
        m.backend
            .call_progress(owner, another, CallState::Ended)
            .unwrap();
    }
    assert!(m.backend.unresolved().is_none());
    assert_eq!(
        peer.recv(&mut [0]).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    bus.owner.release_name(MM)?;
    assert_eq!(
        exchange(&bus, &mut m, read(), false)?.msg_type(),
        MessageType::Error
    );
    Ok(())
}
