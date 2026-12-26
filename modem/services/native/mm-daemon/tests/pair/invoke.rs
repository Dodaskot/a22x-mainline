//! Exercise only the private MM with synthetic inputs. The paired owner's
//! image is checked as data, and its name is held by this private client.
use super::*;
#[path = "incoming_policy.rs"]
mod incoming_policy;
#[path = "isolated.rs"]
mod isolated;
#[path = "mailbox.rs"]
mod mailbox;
#[path = "voicemail.rs"]
mod voicemail;
use dbus::arg::{PropMap, RefArg};

type PathArg = Object<'static>;
type Values = Vec<Variant<Box<dyn RefArg>>>;

const ACTIONS: [&str; 9] = [
    "CreateCall",
    "Start",
    "Accept",
    "Hangup",
    "Create",
    "Send",
    "Initiate",
    "Respond",
    "Cancel",
];

fn body(action: &str) -> Values {
    match action {
        "Create" | "CreateCall" => {
            let mut props = PropMap::new();
            props.insert("number".into(), Variant(Box::new("00000001".to_string())));
            if action == "Create" {
                props.insert("text".into(), Variant(Box::new("synthetic".to_string())));
            }
            vec![Variant(Box::new(props))]
        }
        "Initiate" | "Respond" => vec![Variant(Box::new("1".to_string()))],
        _ => vec![],
    }
}

fn invoke(
    bus: &Connection,
    parent: &PathArg,
    generation: u64,
    path: &PathArg,
    action: &str,
) -> Result<Vec<Variant<PathArg>>, String> {
    let (result,) = bus
        .with_proxy(MM, ROOT, TIMEOUT)
        .method_call(
            AUTH,
            "Invoke",
            (
                parent.clone(),
                generation,
                path.clone(),
                action,
                body(action),
            ),
        )
        .map_err(|e| {
            e.name()
                .unwrap()
                .strip_prefix("org.freedesktop.ModemManager1.Error.Core.")
                .unwrap_or_else(|| panic!("unexpected error: {:?}", e.name()))
                .to_string()
        })?;
    Ok(result)
}

fn activate(f: &Fixture, mm: &Worker) -> Vec<u8> {
    let (name,): (String,) = daemon(&f.bus)
        .method_call(DBUS, "GetNameOwner", (MM,))
        .unwrap();
    let (id,): (String,) = daemon(&f.bus).method_call(DBUS, "GetId", ()).unwrap();
    files::private(&f.root.join("run/a22x-ofono-native"));
    files::private(&f.root.join("var/lib/a22x-ofono-native"));
    let record = format!("1 {id} {name} {} 23456 1 1\n", mm.0.id());
    files::put(&f.root.join(GUARD), record.as_bytes(), 0o600);
    let proc = f.root.join(format!("proc/{}", std::process::id()));
    fs::create_dir_all(&proc).unwrap();
    symlink(f.root.join(&OWNER[1..]), proc.join("exe")).unwrap();
    assert_eq!(
        f.bus.request_name(OF, false, false, true).unwrap(),
        RequestNameReply::PrimaryOwner
    );
    record.into_bytes()
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn standin_nine_calls_before_while_and_after_ownership() {
    verify_namespace();
    for slot in 1..=2 {
        let mut f = fixture(60 + slot, true, None);
        let mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
        let parent = Object::from(format!("{ROOT}/Modem/{}", slot - 1));
        let other = Object::from(format!("{ROOT}/Modem/{}", 2 - slot));
        let initial = snapshot(&f.bus);
        assert!(initial.1.is_empty());
        assert_eq!(initial.0[&parent].2, 1);
        for action in ACTIONS {
            assert_eq!(
                invoke(&f.bus, &parent, 1, &parent, action).unwrap_err(),
                "Unauthorized",
                "{action} before claim"
            );
        }
        let guard = activate(&f, &mm);
        let draft = |action| {
            let mut reply = invoke(&f.bus, &parent, 1, &parent, action).unwrap();
            assert_eq!(reply.len(), 1);
            reply.pop().unwrap().0
        };
        let sms = draft("Create");
        let call = draft("CreateCall");
        let target = |action| match action {
            "Start" | "Accept" | "Hangup" => &call,
            "Send" => &sms,
            _ => &parent,
        };
        let current = snapshot(&f.bus);
        assert_eq!(current.1.len(), 2);
        for id in [&call, &sms] {
            assert_eq!(current.1[id], (slot as u32, 1, false));
        }
        // The second connection has the same UID and PID. It is not the
        // exact unique DBus owner admitted by the paired policy.
        let observer =
            Connection::new_address(&format!("unix:path={}/bus", f.root.display())).unwrap();
        for action in ACTIONS {
            let path = target(action);
            assert_eq!(
                invoke(&observer, &parent, 1, path, action).unwrap_err(),
                "Unauthorized",
                "{action} from another sender"
            );
            assert_eq!(
                invoke(&f.bus, &parent, 2, path, action).unwrap_err(),
                "WrongState",
                "{action} generation mismatch"
            );
            let expected = if path == &parent {
                "InvalidArgs"
            } else {
                "WrongState"
            };
            assert_eq!(
                invoke(&f.bus, &other, 1, path, action).unwrap_err(),
                expected,
                "{action} cross-slot"
            );
        }
        for action in ["Respond", "Cancel"] {
            assert_eq!(
                invoke(&f.bus, &parent, 1, &parent, action).unwrap_err(),
                "WrongState"
            );
        }
        assert_eq!(snapshot(&f.bus), current);
        // A visible Call, even a draft, belongs to the audio roster. Clear
        // the draft through ordinary MM before testing a clean retirement.
        // A release with an outstanding lease is a separate terminal case.
        let (): () = f
            .bus
            .with_proxy(MM, parent.clone(), TIMEOUT)
            .method_call(
                "org.freedesktop.ModemManager1.Modem.Voice",
                "DeleteCall",
                (call.clone(),),
            )
            .unwrap();
        let current = snapshot(&f.bus);
        assert_eq!(current.1.len(), 1);
        assert_eq!(current.1[&sms], (slot as u32, 1, false));
        assert!(pending(&f.root).is_empty());
        quiet(&mut f.reader);
        f.bus.release_name(OF).unwrap();
        for action in ACTIONS {
            assert_eq!(
                invoke(&f.bus, &parent, 1, target(action), action).unwrap_err(),
                "Unauthorized",
                "{action} after release"
            );
        }
        assert_eq!(snapshot(&f.bus), current);
        assert!(pending(&f.root).is_empty());
        assert_eq!(fs::read(f.root.join(GUARD)).unwrap(), guard);
        quiet(&mut f.reader);
        println!("slot {slot}: admitted drafts 2, unbound session 2, denied 5 x 9, writes 0");
    }
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn standin_voice_draft_on_loss_is_terminal() {
    verify_namespace();
    for slot in 1..=2 {
        let mut f = fixture(70 + slot, true, None);
        let mut mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
        let parent = Object::from(format!("{ROOT}/Modem/{}", slot - 1));
        snapshot(&f.bus);
        let guard = activate(&f, &mm);
        let call = invoke(&f.bus, &parent, 1, &parent, "CreateCall").unwrap();
        assert_eq!(call.len(), 1);
        let child = &call[0].0;
        assert_eq!(snapshot(&f.bus).1[child], (slot as u32, 1, false));
        quiet(&mut f.reader);
        let markers = pending(&f.root);
        assert_eq!(markers.len(), 1);
        assert_eq!(markers[0].len(), 40);
        assert_eq!(&markers[0][..6], b"MMIO02");
        assert_eq!(markers[0][6], slot as u8);
        // The object has no pending dial. The shared audio lease still
        // makes this an unclean retirement, even before a Start request.
        f.bus.release_name(OF).unwrap();
        mm.closed();
        assert_eq!(fs::read(f.root.join(GUARD)).unwrap(), guard);
        assert_eq!(pending(&f.root), markers);
        quiet(&mut f.reader);
        println!("slot {slot}: draft release code 73, unchanged guard and lease, writes 0");
    }
}

#[test]
#[ignore = "isolated bwrap per module documentation"]
fn standin_never_combines_pair_and_adapter_fixture() {
    verify_namespace();
    let mut f = fixture(65, true, None);
    let mut cmd = selected(&f.image, &f.root);
    cmd.arg("--adapter-fixture");
    limited(&mut cmd, &f.root);
    let mut child = Worker(cmd.spawn().unwrap());
    child.closed();
    let mut stdout = Vec::new();
    child
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .unwrap();
    assert!(stdout.is_empty());
    let (owned,): (bool,) = daemon(&f.bus)
        .method_call(DBUS, "NameHasOwner", (MM,))
        .unwrap();
    assert!(!owned);
    assert!(!f.root.join(GUARD).exists());
    assert!(pending(&f.root).is_empty());
    quiet(&mut f.reader);
}
