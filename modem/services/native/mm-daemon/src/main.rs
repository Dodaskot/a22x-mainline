//! Exactly one MM provider. Service and qualification profiles are built
//! separately. The service never accepts a runtime-supplied device or bus.
// Only sha_armv8 allows itself CPU instructions behind their feature check.
#![deny(unsafe_code)]
mod admission;
mod api;
mod audio;
mod bearers;
mod bus;
#[cfg(test)]
mod bus_schema_tests;
#[cfg(all(feature = "service", not(feature = "guest")))]
mod calm;
#[allow(dead_code)]
#[path = "../../src/bin/shared/contract.rs"]
mod contract;
#[cfg(all(feature = "service", not(feature = "guest")))]
mod controls;
mod data;
#[cfg(all(feature = "service", not(feature = "guest")))]
mod early_access;
mod engine;
mod incoming;
#[path = "../../src/bin/shared/mm_properties.rs"]
mod mm_properties;
#[path = "../../src/bin/private_bus/mm_signatures.rs"]
mod mm_signatures;
mod mm_wait;
#[cfg(not(feature = "guest"))]
mod modes;
#[cfg(not(feature = "guest"))]
mod nodes;
#[cfg(feature = "guest")]
#[path = "guest.rs"]
mod nodes;
#[allow(dead_code)]
#[path = "../../src/bin/shared/ownership.rs"]
mod ownership;
#[cfg(not(feature = "guest"))]
mod profiles;
mod service;
mod sha;
mod source;
#[cfg(test)]
mod startup_tests;
mod transport;
#[cfg(test)]
#[path = "../../../voice-service/tests/support/mod.rs"]
mod voice_fixture;
mod wire;

#[cfg(not(feature = "service"))]
use bus::{MM, OFONO};
use dbus::blocking::Connection;
use service::Manager;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// The last fixed, non-payload stage, printed with a failure.
#[cfg(feature = "service")]
static STAGE: std::sync::Mutex<&'static str> = std::sync::Mutex::new("arguments");
fn stage(_stage: &'static str) {
    #[cfg(not(feature = "service"))]
    if std::env::var_os("A22X_MM_TEST_STAGES").is_some() {
        eprintln!("stage={_stage}")
    }
    #[cfg(feature = "service")]
    if let Ok(mut current) = STAGE.lock() {
        *current = _stage
    }
}

/// Fixed lifecycle text for the journal, without subscriber data.
fn note(_text: &'static str) {
    #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
    eprintln!("a22x-modemd: {_text}");
}

fn generation(raw: &str) -> Result<u64> {
    let value = raw.parse::<u64>()?;
    if value == 0 || value == u64::MAX || value.to_string() != raw {
        return Err("invalid generation".into());
    }
    Ok(value)
}

fn run(args: &[String]) -> Result<()> {
    if args == ["--version"] {
        println!("a22x-modemd {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args == ["--help"] {
        #[cfg(not(feature = "service"))]
        println!("a22x-modemd --private-socket PATH --t-first UINT [--stage-io | --voice-fixture | --n084-fixture]");
        #[cfg(feature = "service")]
        println!("a22x-modemd --service --run-ns N");
        return Ok(());
    }
    #[cfg(feature = "service")]
    {
        let [mode, key, run] = args else {
            return Err("arguments".into());
        };
        if mode != "--service" || key != "--run-ns" {
            return Err("arguments".into());
        }
        let generation = generation(run)?;
        let socket = admission::service::SYSTEM;
        use std::os::unix::fs::FileTypeExt;
        // Refuse the wrong host before opening even the fixed bus socket.
        if std::env::consts::ARCH != "aarch64" || std::fs::metadata("/proc/self")?.uid() != 0 {
            return Err("unavailable".into());
        }
        stage("guest-guard");
        let nodes = nodes::Nodes::system().map_err(|_| "input")?;
        stage("bus-socket");
        let meta = Path::new(socket).symlink_metadata()?;
        if !meta.file_type().is_socket() || meta.uid() != 0 {
            return Err("unavailable".into());
        }
        let connection = mm_wait::connect(&format!("unix:path={socket}"))?;
        supervised(&connection, Path::new("/"), socket, 0, nodes, generation)
    }
    #[cfg(not(feature = "service"))]
    private(args)
}

#[cfg(not(feature = "service"))]
fn private(args: &[String]) -> Result<()> {
    let adapters = matches!(args.last(),Some(flag) if flag=="--adapter-fixture");
    let n084 = matches!(args.last(),Some(flag) if flag=="--n084-fixture");
    let voice_fixture = matches!(args.last(),Some(flag) if flag=="--voice-fixture");
    let stage = n084 || voice_fixture || matches!(args.last(),Some(flag) if flag=="--stage-io");
    let argv = if stage || adapters {
        &args[..args.len() - 1]
    } else {
        args
    };
    let [profile, socket, key, millis] = argv else {
        return Err("arguments".into());
    };
    if adapters && key != "--selected-run-ns"
        || profile != "--private-socket"
        || (key != "--t-first" && key != "--selected-run-ns")
    {
        return Err("arguments".into());
    }
    let uid = std::fs::metadata("/proc/self")?.uid();
    let address = ownership::private_address(socket)?;
    let socket = Path::new(socket);
    let root = socket.parent().ok_or("missing directory")?;
    for path in [root, socket] {
        if path.symlink_metadata()?.uid() != uid {
            return Err("unexpected owner".into());
        }
    }
    let connection = mm_wait::connect(&address)?;
    let nodes = nodes::Nodes::fixture(root, uid).map_err(|_| "nodes")?;
    if key == "--selected-run-ns" {
        if stage {
            return Err("arguments".into());
        }
        return supervised(
            &connection,
            root,
            socket.to_str().ok_or("socket")?,
            uid,
            nodes,
            generation(millis)?,
            adapters,
        );
    }
    let first = millis.parse::<u32>()?;
    if first == 0 || millis != &first.to_string() {
        return Err("invalid run".into());
    }
    ownership::check(&connection, &[MM, OFONO], None)?;
    let mut source = source::Source::new(nodes, first, None).map_err(|_| "source")?;
    let input = source.publication().map_err(|_| "invalid epoch")?;
    let config = if n084 {
        Some(transport::Configuration::N084(
            root,
            &source.nodes,
            source.epoch().ok_or("run")?,
        ))
    } else if stage {
        Some(transport::Configuration::Datagram(root))
    } else {
        None
    };
    let mut manager = Manager::new(&connection, uid, config, None, source.epoch().ok_or("run")?)?;
    if voice_fixture {
        manager.enable_voice_fixture()?;
    }
    manager.update(input, false)?;
    // Acquire the well-known name only after the initial validated image.
    ownership::claim(&connection, &[MM], None)?;
    println!("READY");
    serve(&connection, &mut manager, &mut source, None)
}

fn supervised(
    connection: &Connection,
    root: &Path,
    socket: &str,
    uid: u32,
    nodes: nodes::Nodes,
    run: u64,
    #[cfg(not(feature = "service"))] adapters: bool,
) -> Result<()> {
    stage("profile");
    let policy = admission::Admission::open(connection, root, socket, uid)?;
    #[cfg(not(feature = "service"))]
    if adapters && policy.waiting_for_pair() {
        return Err("unsupported paired fixture".into());
    }
    stage("lines");
    let mut source =
        source::Source::new(nodes, (run / 1_000_000) as u32, Some(run)).map_err(|_| "source")?;
    let input = source.publication().map_err(|_| "invalid epoch")?;
    if source.epoch() != Some(run) {
        return Err("unconfirmed generation".into());
    }
    #[cfg(not(feature = "guest"))]
    let journal = root.join(admission::service::JOURNAL);
    #[cfg(not(feature = "guest"))]
    let config = Some(transport::Configuration::N084(&journal, &source.nodes, run));
    #[cfg(feature = "guest")]
    let config = None;
    stage("backend");
    let mut manager = Manager::new(
        connection,
        uid,
        config,
        Some(&policy),
        #[cfg(not(feature = "guest"))]
        run,
    )?;
    stage("initial-observation");
    manager.update(input, false)?;
    // Re-check the run after obtaining exclusive ownership of all inputs.
    manager.update(source.publication().map_err(|_| "epoch lost")?, false)?;
    #[cfg(not(feature = "guest"))]
    {
        stage("inbox");
        manager.attach_inbox()?;
        manager.update(source.publication().map_err(|_| "epoch lost")?, false)?;
    }
    stage("owner");
    policy.claim(connection)?;
    #[cfg(not(feature = "service"))]
    if adapters {
        manager.enable_adapter_fixture()?;
    }
    stage("serve");
    #[cfg(not(feature = "service"))]
    println!("READY");
    serve(connection, &mut manager, &mut source, Some(&policy))
}

fn serve(
    connection: &Connection,
    manager: &mut Manager<'_>,
    source: &mut source::Source,
    policy: Option<&admission::Admission>,
) -> Result<()> {
    let period = Duration::from_millis(150);
    #[cfg(all(feature = "service", not(feature = "guest")))]
    let stop = a22x_ims_runtime::Termination::install().map_err(|_| "termination handler")?;
    use mm_wait::Deadline;
    let progress_at =
        |manager: &Manager<'_>| Deadline::after(|| manager.wait().max(Duration::from_millis(1)));
    let mut next = Deadline::after(|| period)?;
    let mut progress = progress_at(manager)?;
    #[cfg(all(feature = "service", not(feature = "guest")))]
    let mut calm = calm::Calm::default();
    loop {
        #[cfg(not(feature = "guest"))]
        let ims = manager.ims_fds();
        #[cfg(feature = "guest")]
        let ims = [];
        let deadline = next.min(progress);
        let (request, ims_ready) = mm_wait::wait(connection.channel(), deadline, &ims)?;
        // A message already in libdbus' queue is not proof that the bus
        // is still connected. Process a pending disconnect before any work.
        connection
            .channel()
            .read_write(Some(Duration::ZERO))
            .map_err(|_| "bus disconnected")?;
        if !connection.channel().is_connected() {
            return Err("bus disconnected".into());
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if stop.requested() {
            return manager.shutdown(source, request);
        }
        // The phone spends nearly all its time here. One small file says
        // whether anything has happened since the last complete turn.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        {
            let quiet = request.is_none() && !ims_ready;
            if calm.skip(quiet, || manager.rest(), || source.mark().ok())? {
                next = Deadline::after(|| period)?;
                progress = next;
                continue;
            }
        }
        let data_reply = request.as_ref().is_some_and(|m| manager.data_reply(m));
        let sensitive = data_reply || request.as_ref().is_some_and(Manager::sensitive);
        let mutating = request.as_ref().is_some_and(Manager::mutating);
        if let Some(policy) = policy {
            if let Some(message) = &request {
                policy.watch(connection, message, || manager.generations())?
            }
            if sensitive || next.due()? {
                policy.current(connection)?
            }
        }
        if next.due()? || sensitive {
            manager.update(
                source.publication().map_err(|_| "source epoch ended")?,
                true,
            )?;
            next = Deadline::after(|| period)?;
        }
        // Discovery clients often send large bursts of Get/GetAll. Their
        // immutable replies must not cause two full scans per property. A
        // separate absolute deadline keeps asynchronous replies and tones
        // progressing even if that burst never leaves the channel empty.
        let due = ims_ready || sensitive || request.is_none() || progress.due()?;
        // A due IMS/data turn must not spend an event after its revocation
        // has already been dequeued. Moving the message leaves no second
        // dispatch below. Preserve both the admission and polling schedule.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        let request = match request {
            Some(message) if due && manager.before_poll(&message) => {
                manager.accept(message)?;
                None
            }
            other => other,
        };
        if due {
            manager.poll(source)?;
            progress = progress_at(manager)?;
        }
        if let Some(message) = request {
            manager.accept(message)?;
            if mutating || data_reply {
                manager.poll(source)?;
                progress = progress_at(manager)?;
            }
        }
        connection.channel().flush();
    }
}

/// The SIMs are still appearing in the first minutes, and every second counts
/// for the first connection.
#[cfg(all(feature = "service", not(feature = "guest")))]
fn restart_pause(boot_ns: u64) -> Duration {
    if boot_ns < 120_000_000_000 {
        Duration::from_millis(300)
    } else {
        Duration::from_secs(4)
    }
}

/// systemd's RestartPreventExitStatus= of the unit: the system's layout or
/// a distribution input refuses the service, so restarts cannot help.
#[cfg_attr(not(feature = "service"), allow(dead_code))]
const EX_CONFIG: i32 = 78;
/// Every other failure: systemd restarts the service with a growing delay.
const EX_TEMPFAIL: i32 = 73;

/// Only an admission refusal of the layout ends the restarts; a failure
/// of another kind, or of unknown kind, is treated as passing. Private
/// buses have no unit and keep the one code.
fn exit_code(err: &(dyn std::error::Error + 'static)) -> i32 {
    #[cfg(feature = "service")]
    if let Some(admission::Fail::Layout) = err.downcast_ref::<admission::Fail>() {
        return EX_CONFIG;
    }
    let _ = err;
    EX_TEMPFAIL
}

fn main() {
    let args: Option<Vec<_>> = std::env::args_os()
        .skip(1)
        .take(6)
        .map(|s| s.into_string().ok())
        .collect();
    let result = match args.as_deref() {
        Some(args) => run(args),
        None => Err("arguments".into()),
    };
    if let Err(_err) = result {
        let code = exit_code(_err.as_ref());
        #[cfg(feature = "guest")]
        if let Ok(stage) = STAGE.lock() {
            eprintln!("a22x-modemd guest stage={stage}");
        }
        #[cfg(feature = "service")]
        {
            let stage = STAGE.lock().map_or("unknown", |s| *s);
            eprintln!("a22x-modemd: diag err={_err} stage={stage}");
            if code == EX_CONFIG {
                eprintln!(
                    "a22x-modemd: the system refuses the service at stage {stage}; \
                     no automatic restart. Install or repair what this stage names, \
                     then restart a22x-modemd.service"
                );
            }
        }
        eprintln!("a22x-modemd: service unavailable");
        // A D-Bus activation request skips systemd's restart delay. Wait
        // here, with the bus name already released, so that neither a
        // passing fault nor a refusal of the layout (EX_CONFIG, which ends
        // systemd's own restarts) spins on activation requests.
        #[cfg(all(feature = "service", not(feature = "guest")))]
        std::thread::sleep(restart_pause(
            a22x_n084_io::clock().map_or(u64::MAX, |c| c.boot_ns),
        ));
        std::process::exit(code)
    }
}

#[cfg(test)]
mod exit_tests {
    use super::*;

    #[test]
    fn only_a_layout_refusal_ends_the_restarts() {
        let code = |e: Box<dyn std::error::Error>| exit_code(e.as_ref());
        let layout = if cfg!(feature = "service") {
            EX_CONFIG
        } else {
            EX_TEMPFAIL
        };
        assert_eq!(code(admission::Fail::Layout.into()), layout);
        for fail in [
            admission::Fail::Policy,
            admission::Fail::Usage,
            admission::Fail::Owner,
            admission::Fail::Conflict,
            admission::Fail::Reconcile,
        ] {
            assert_eq!(code(fail.into()), EX_TEMPFAIL);
        }
        assert_eq!(code("bus disconnected".into()), EX_TEMPFAIL);
        assert_eq!(
            code(std::io::Error::from(std::io::ErrorKind::NotFound).into()),
            EX_TEMPFAIL
        );
    }

    #[test]
    fn the_unit_prevents_a_restart_only_for_the_layout_code() {
        let unit = include_str!("../profile/a22x-modemd-r1.service.in");
        let lines: Vec<_> = unit.lines().collect();
        assert!(lines.contains(&"Restart=on-failure"));
        assert!(lines.contains(&format!("RestartPreventExitStatus={EX_CONFIG}").as_str()));
        assert!(!unit.contains(&format!("{EX_TEMPFAIL}")));
        assert!(lines.contains(&"RestartSec=1"));
        assert!(lines.contains(&"RestartSteps=5"));
        assert!(lines.contains(&"RestartMaxDelaySec=60"));
    }
}
