//! Only synthetic systemd properties on a fresh Unix socket. No activation.
use super::*;
use dbus::arg::Variant;
use dbus::blocking::Connection;
use dbus::channel::Sender;
use dbus::{Message, MessageType, Path as BusPath};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{atomic::AtomicBool, Arc};
use std::time::Duration;

pub(super) struct Broker(Child);
impl Drop for Broker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn answer(req: Message, fault: u32) -> Message {
    assert!(!req.get_auto_start());
    let reply = req.method_return();
    match req.member().as_deref().unwrap() {
        "GetUnit" => {
            let unit = req.read1::<String>().unwrap();
            let path = match unit.as_str() {
                "a22x-modemd.service" => "/fixture/manager",
                "a22x-ofono.service" => "/fixture/adapter",
                _ => panic!("unexpected unit"),
            };
            reply.append1(BusPath::from(path))
        }
        "Get" => {
            let (_, key) = req.read2::<String, String>().unwrap();
            let owner = req.path().as_deref() == Some("/fixture/adapter");
            match key.as_str() {
                "MainPID" => reply.append1(Variant(if fault == 1 {
                    3
                } else if owner {
                    OWN
                } else {
                    PID
                })),
                "LoadState" => reply.append1(Variant(if fault == 2 { "error" } else { "loaded" })),
                "FragmentPath" => reply.append1(Variant(if fault == 3 {
                    "/wrong"
                } else if owner {
                    OWNER_UNIT
                } else {
                    MM_UNIT
                })),
                "Type" => reply.append1(Variant(if fault == 4 {
                    "simple"
                } else if owner {
                    "exec"
                } else {
                    "dbus"
                })),
                "BusName" => reply.append1(Variant(if fault == 5 {
                    "other"
                } else if owner {
                    ""
                } else {
                    "org.freedesktop.ModemManager1"
                })),
                "Restart" => reply.append1(Variant(match (fault, owner) {
                    (6, _) => "always",
                    (_, true) => "no",
                    _ => "on-failure",
                })),
                "ActiveState" => reply.append1(Variant(if fault == 7 {
                    "inactive"
                } else if owner {
                    "activating"
                } else {
                    "active"
                })),
                "DropInPaths" => {
                    let mut paths = if owner { vec![] } else { vec![MM_DROP] };
                    if fault == 8 {
                        paths.push("/unexpected");
                    }
                    reply.append1(Variant(paths))
                }
                "ExecStart" | "ExecStartPost" => {
                    let mut args = match (key.as_str(), owner) {
                        ("ExecStart", true) => vec![
                            OWNER,
                            "--service",
                            "--bus-socket",
                            "/run/dbus/system_bus_socket",
                        ],
                        ("ExecStart", false) => vec![pins::MANAGER_LAUNCH],
                        (_, true) => vec![pins::ADAPTER_READY, "${MAINPID}"],
                        (_, false) => vec![],
                    };
                    let corrupt = (key == "ExecStart" && fault == 9)
                        || (key == "ExecStartPost" && fault == 10);
                    if corrupt {
                        args.push("extra");
                    }
                    let records = if args.is_empty() {
                        vec![]
                    } else {
                        vec![(
                            args[0],
                            args,
                            fault == 11,
                            0u64,
                            0u64,
                            0u64,
                            0u64,
                            0u32,
                            0i32,
                            0i32,
                        )]
                    };
                    reply.append1(Variant(records))
                }
                _ => panic!("unexpected property"),
            }
        }
        _ => panic!("unexpected method"),
    }
}

pub(super) fn bus() -> (Broker, Connection, Connection) {
    let root = scratch();
    let address = format!("unix:path={}", root.join("bus").display());
    let config = root.join("bus.conf");
    fs::write(&config,format!(r#"<busconfig><type>session</type><listen>{address}</listen><auth>EXTERNAL</auth>
          <policy context="default"><allow send_destination="*" eavesdrop="false"/><allow receive_sender="*"/><allow own="*"/></policy></busconfig>"#)).unwrap();
    let mut broker = Broker(
        Command::new("/usr/bin/dbus-daemon")
            .args(["--nofork", "--print-address=1"])
            .arg(format!("--config-file={}", config.display()))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(broker.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim().split(',').next(), Some(address.as_str()));
    let client = Connection::new_address(&address).unwrap();
    let server = Connection::new_address(&address).unwrap();
    server
        .request_name("org.freedesktop.systemd1", false, false, true)
        .unwrap();
    (broker, client, server)
}

#[test]
#[ignore = "isolated tmpfs and private bus"]
fn loaded_units_and_wrong_manager_pid() {
    let lab = Lab::new(Source::Boot);
    let (_broker, client, server) = bus();
    let peer = server.unique_name().to_string();
    let fault = Arc::new(AtomicU32::new(0));
    let end = Arc::new(AtomicBool::new(false));
    let changed = fault.clone();
    let stop = end.clone();
    let worker = std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            if let Some(req) = server
                .channel()
                .blocking_pop_message(Duration::from_millis(50))
                .unwrap()
            {
                if req.msg_type() == MessageType::MethodCall {
                    let reply = answer(req, changed.load(Ordering::SeqCst));
                    server.send(reply).unwrap();
                    server.channel().flush();
                }
            }
        }
    });
    let proof = lab.open().unwrap();
    // The test may also be the only PID 1 of a fresh PID namespace. It
    // still owns only a synthetic daemon, no host units and no privileges.
    let first = std::process::id() == 1;
    println!("private manager at namespace PID 1 = {first}");
    assert_eq!(proof.manager(&client, PID, false).is_ok(), first);
    if first {
        assert!(proof.manager(&client, PID + 1, false).is_err());
    }
    // The control process itself never equals the simulated unit MainPID.
    assert!(proof.manager(&client, PID, true).is_err());
    for n in 0..=11 {
        fault.store(n, Ordering::SeqCst);
        for (pid, owner) in [(PID, false), (OWN, true)] {
            assert_eq!(
                manager::unit(&client, &peer, pid, owner).is_ok(),
                n == 0,
                "condition {n} owner={owner}"
            );
        }
    }
    end.store(true, Ordering::SeqCst);
    worker.join().unwrap();
}
