// Included by the tests of ims_interface.rs. The real helper, the real
// kernel and the real clock; only the journal and the card are stand-ins.
// Runs in a private network namespace: see netns/run.sh of the report.

struct RealHelper(std::path::PathBuf);
impl Launch for RealHelper {
    type Program = ();
    type Process = Child;
    fn open(&self) -> Result<()> {
        Ok(())
    }
    fn submit(&self, (): &()) -> Result<Child> {
        Command::new(&self.0)
            .arg("--sim2-once")
            .env_clear()
            .env("A22X_RUNTIME", "/run/a22x")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|_| Error::Aborted)
    }
}

fn real_link() -> Result<Link> {
    let open = || File::open("/sys/class/net/a22x2").map_err(|_| Error::Stale);
    let first = Link::from_dir(Slot::Two, &open()?)?;
    // The owner of /proc/net is not mapped here: no read_bound.
    let rows = std::fs::read("/proc/net/if_inet6").map_err(|_| Error::Protocol)?;
    let link = first.sample(&rows, &Link::from_dir(Slot::Two, &open()?)?)?;
    let routes = std::fs::read("/proc/net/ipv6_route").ok();
    Ok(link.route(routes.as_deref()))
}

#[test]
#[ignore = "needs a private network namespace with a22x2 and a network behind it"]
fn real_helper_and_kernel() {
    let helper = RealHelper(std::env::var_os("A22X_NET_HELPER").unwrap().into());
    let limit: u64 = std::env::var("A22X_NET_SECONDS").unwrap().parse().unwrap();
    let began = std::time::Instant::now();
    let mut owner = State::<Child, ()>::default();
    let mut gate = Gate::default();
    let mut told = String::new();
    let ready = loop {
        let at = began.elapsed();
        if at.as_secs() >= limit {
            break None;
        }
        let now = 1_000_000_000 + at.as_nanos() as u64;
        let current = real_link().ok().map(|link| Observation {
            link: Some(link),
            ..observe(false)
        });
        let step = owner.turn(now, current.clone(), &helper, &mut gate);
        let renewed = owner.renew(now, current.as_ref(), &helper);
        let text = format!(
            "{step:?} {renewed:?} exit={:?} fault={}",
            owner.last_exit, owner.fault
        );
        if text != told {
            eprintln!("mm {:7.3} {text}", at.as_secs_f64());
            told = text;
        }
        if step == Ok(Step::Ready) {
            break Some((at.as_secs_f64(), current.unwrap().link.unwrap().routed()));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    let claims = gate
        .log
        .borrow()
        .iter()
        .filter(|e| matches!(e, Event::Claim(_)))
        .count();
    eprintln!(
        "mm result ready={ready:?} claims={claims} fault={}",
        owner.fault
    );
}
