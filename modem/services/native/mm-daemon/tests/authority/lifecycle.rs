//! Native-only lifecycle assertions. The bundled dictionary provider does not
//! construct Modemd or run its supervisor hooks, so it is not an exit oracle.
use super::*;
use std::os::unix::process::ExitStatusExt;

const DBUS: &str = "org.freedesktop.DBus";
const DC: &str = "/org/freedesktop/DBus";

fn wait_unowned(bus: &Connection) {
    let end = Instant::now() + TIMEOUT;
    loop {
        let (live,): (bool,) = bus
            .with_proxy(DBUS, DC, TIMEOUT)
            .method_call(DBUS, "NameHasOwner", (MM,))
            .unwrap();
        if !live {
            return;
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(5));
    }
}

fn term(child: &mut Process) {
    assert!(child.0.try_wait().unwrap().is_none());
    let pid = i32::try_from(child.0.id()).unwrap();
    // SAFETY: this live process is the test's own unreaped child. Its
    // supervisor is this test, never a service manager on the host.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    assert_eq!(child.wait().signal(), Some(libc::SIGTERM));
}

#[test]
#[ignore = "run in a private bwrap fixture with no host bus"]
fn turnover_is_bound_to_mm_instance() {
    let mut e = Endpoint::new(Provider::Native);
    let retired = [e.create(1, 1, "Create"), e.create(2, 1, "CreateCall")];
    release(&e.bus);
    let mut rejected = e.lab.start();
    assert_eq!(rejected.wait().code(), Some(73));
    assert_eq!(snapshot(&e.bus).2.len(), 2);
    term(&mut e._owner);
    wait_unowned(&e.bus);
    let mut fresh = e.lab.manager();
    let (owner,): (String,) = e
        .bus
        .with_proxy(DBUS, DC, TIMEOUT)
        .method_call(DBUS, "GetNameOwner", (MM,))
        .unwrap();
    assert_ne!(e.unique, owner);
    claim(&e.bus);
    let (_, lines, children) = snapshot(&e.bus);
    assert!(children.is_empty());
    assert_eq!(lines.len(), 2);
    for (slot, old, method, create) in [
        (1, &retired[0], "Send", "Create"),
        (2, &retired[1], "Start", "CreateCall"),
    ] {
        assert_eq!(lines[&modem(slot)].2, 1);
        assert_eq!(
            invoke(&e.bus, slot, 1, old, method, vec![]).unwrap_err(),
            "NotFound"
        );
        let (new,) = match invoke(&e.bus, slot, 1, &modem(slot), create, draft(create))
            .unwrap()
            .as_slice()
        {
            [Variant(path)] => (path.clone(),),
            _ => panic!("one object path expected"),
        };
        assert_ne!(&new, old);
        assert_eq!(snapshot(&e.bus).2[&new], (u32::from(slot), 1, false));
    }
    assert!(e.lab.markers().is_empty());
    e.peer.set_nonblocking(true).unwrap();
    assert_eq!(
        e.peer.recv(&mut [0u8; 1025]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    release(&e.bus);
    term(&mut fresh);
    wait_unowned(&e.bus);
    println!("lifecycle\tconflict=73\tterm=SIGTERM\treleased=2\tstale_children=2\tframes=0");
}

#[test]
#[ignore = "run in a private bwrap fixture with no host bus"]
fn lost_bus_when_quiescent() {
    let mut e = Endpoint::new(Provider::Native);
    release(&e.bus);
    assert_eq!(snapshot(&e.bus).2.len(), 0);
    e._daemon.stop();
    assert_eq!(e._owner.wait().code(), Some(73));
    assert!(e.lab.markers().is_empty());
    e.peer.set_nonblocking(true).unwrap();
    assert_eq!(
        e.peer.recv(&mut [0u8; 1025]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    println!("lifecycle\tbus_outage=73\tpending=0\tframes=0");
}

#[test]
#[ignore = "run in a private bwrap fixture with no host bus"]
fn unresolved_restart_is_rejected() {
    for slot in [1, 2] {
        let mut e = Endpoint::new(Provider::Native);
        let path = e.create(slot, 1, "Create");
        let _serial = e.send(slot, &path, "Send", vec![]);
        let (_addr, _reply, marker) = receive(&e.peer, &e.lab.0, slot, 4);
        let before = fs::read(&marker).unwrap();
        assert_eq!(before.len(), 32);
        term(&mut e._owner);
        wait_unowned(&e.bus);
        release(&e.bus);
        let mut attempt = e.lab.start();
        assert_eq!(attempt.wait().code(), Some(73));
        wait_unowned(&e.bus);
        assert_eq!(e.lab.markers().as_slice(), std::slice::from_ref(&marker));
        assert_eq!(fs::read(marker).unwrap(), before);
        e.peer.set_nonblocking(true).unwrap();
        assert_eq!(
            e.peer.recv(&mut [0u8; 1025]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        println!("lifecycle\trestart_slot={slot}\trefusal=73\tretained=true\tfollowup=0");
    }
}
