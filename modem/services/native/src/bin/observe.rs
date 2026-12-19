//! Fixed, passive n084 reader. No argument, environment variable or input
//! stream selects an object path. There is no hardware command channel.
#![deny(unsafe_code)]
use a22x_telephony::{
    passive::{healthy_run, Failure, Pair, Projection, Window, MAX_STATE},
    registration::{Registration, MAX_RECORD},
};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

const ROOT: &str = "/sys/kernel/debug/a22x_sms";
const STATE: &str = "state";
const SIM2: &str = "sim2_v2";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stop {
    Usage,
    Unavailable,
    Deferred,
    Identity,
    Oversize,
    Health(Failure),
    Clock,
    Interrupted,
}

impl From<Failure> for Stop {
    fn from(error: Failure) -> Self {
        Self::Health(error)
    }
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::WouldBlock {
            Self::Deferred
        } else {
            Self::Unavailable
        }
    }
}

impl Stop {
    fn code(self) -> u8 {
        match self {
            Self::Usage => 64,
            Self::Identity | Self::Oversize | Self::Health(_) => 65,
            Self::Unavailable => 69,
            Self::Clock => 70,
            Self::Deferred | Self::Interrupted => 75,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Config {
    startup: u32,
    samples: u32,
    interval_ms: u32,
}

fn parse(args: &[String]) -> Result<Config, Stop> {
    let [profile, key1, startup, key2, samples, key3, interval] = args else {
        return Err(Stop::Usage);
    };
    if profile != "--n084"
        || key1 != "--startup-ms"
        || key2 != "--samples"
        || key3 != "--interval-ms"
    {
        return Err(Stop::Usage);
    }
    let number = |raw: &str| {
        if raw.starts_with('0') || raw.len() > 10 || !raw.bytes().all(|c| c.is_ascii_digit()) {
            return Err(Stop::Usage);
        }
        raw.parse::<u32>().map_err(|_| Stop::Usage)
    };
    let config = Config {
        startup: number(startup)?,
        samples: number(samples)?,
        interval_ms: number(interval)?,
    };
    if config.startup == 0
        || !(1..=31).contains(&config.samples)
        || !(250..=2000).contains(&config.interval_ms)
    {
        return Err(Stop::Usage);
    }
    Ok(config)
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
struct Node(u64, u64);

fn identity(meta: &Metadata, directory: bool) -> Result<Node, Stop> {
    if meta.uid() != 0 || meta.gid() != 0 {
        return Err(Stop::Identity);
    }
    if directory {
        if !meta.is_dir() || meta.mode() & 0o022 != 0 {
            return Err(Stop::Identity);
        }
    } else if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o7777 != 0o400 {
        return Err(Stop::Identity);
    }
    Ok(Node(meta.dev(), meta.ino()))
}

struct Source {
    directory: Node,
    state: Node,
    sim: Node,
}

impl Source {
    fn node(path: &Path, directory: bool) -> Result<Node, Stop> {
        identity(&path.symlink_metadata()?, directory)
    }

    fn attach() -> Result<Self, Stop> {
        let root = Path::new(ROOT);
        if root.canonicalize()? != root {
            return Err(Stop::Identity);
        }
        let directory = Self::node(root, true)?;
        let state = Self::node(&root.join(STATE), false)?;
        let sim = Self::node(&root.join(SIM2), false)?;
        if state == sim
            || state.0 != directory.0
            || sim.0 != directory.0
            || Self::node(root, true)? != directory
        {
            return Err(Stop::Identity);
        }
        Ok(Self {
            directory,
            state,
            sim,
        })
    }

    fn verify(&self, path: &Path, expected: Node) -> Result<(), Stop> {
        if Self::node(Path::new(ROOT), true)? != self.directory
            || Self::node(path, false)? != expected
        {
            return Err(Stop::Identity);
        }
        Ok(())
    }

    fn read(&self, which: Record) -> Result<Vec<u8>, Stop> {
        let (name, expected, bound) = match which {
            Record::Health => (STATE, self.state, MAX_STATE),
            Record::Slot => (SIM2, self.sim, MAX_RECORD),
        };
        let path = PathBuf::from(ROOT).join(name);
        self.verify(&path, expected)?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&path)?;
        if identity(&file.metadata()?, false)? != expected {
            return Err(Stop::Identity);
        }
        // One bounded data read and one EOF check. Never fill gaps by
        // stitching together fragments, reopening or retrying EAGAIN.
        let mut bytes = vec![0; bound + 1];
        let count = file.read(&mut bytes)?;
        if count == 0 {
            return Err(Stop::Unavailable);
        }
        if count > bound || file.read(&mut [0u8; 1])? != 0 {
            return Err(Stop::Oversize);
        }
        if identity(&file.metadata()?, false)? != expected {
            return Err(Stop::Identity);
        }
        self.verify(&path, expected)?;
        bytes.truncate(count);
        Ok(bytes)
    }

    fn sample(&self, window: &mut Window, startup: u32, clock: &Clock) -> Result<Projection, Stop> {
        let before = self.read(Record::Health)?;
        let generation = healthy_run(&before, startup)?;
        let first = self.read(Record::Slot)?;
        let middle = self.read(Record::Health)?;
        if generation != healthy_run(&middle, startup)? {
            return Err(Failure::Generation.into());
        }
        let last = self.read(Record::Slot)?;
        let after = self.read(Record::Health)?;
        let pair = Pair {
            state: [&before, &middle, &after],
            sim2: [&first, &last],
        };
        Ok(window.observe(clock.elapsed()?, startup, pair)?)
    }
}

enum Record {
    Health,
    Slot,
}

// Sole FFI boundary. No pointer into a modem record crosses it.
#[allow(unsafe_code)]
fn clock_ns(id: libc::clockid_t) -> Result<u64, Stop> {
    let mut stamp = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: stamp is an initialized, writable timespec with the target's
    // libc layout. clock_gettime borrows it for the duration of this call.
    if unsafe { libc::clock_gettime(id, &mut stamp) } != 0
        || !(0..1_000_000_000).contains(&stamp.tv_nsec)
        || stamp.tv_sec < 0
    {
        return Err(Stop::Clock);
    }
    (stamp.tv_sec as u64)
        .checked_mul(1_000_000_000)
        .and_then(|v| v.checked_add(stamp.tv_nsec as u64))
        .ok_or(Stop::Clock)
}

struct Clock {
    start: Instant,
    boot: u64,
}

impl Clock {
    fn new() -> Result<Self, Stop> {
        Ok(Self {
            start: Instant::now(),
            boot: clock_ns(libc::CLOCK_BOOTTIME)?,
        })
    }

    fn elapsed(&self) -> Result<u64, Stop> {
        let mono = u64::try_from(self.start.elapsed().as_nanos()).map_err(|_| Stop::Clock)?;
        let boot = clock_ns(libc::CLOCK_BOOTTIME)?
            .checked_sub(self.boot)
            .ok_or(Stop::Clock)?;
        if mono.abs_diff(boot) > 100_000_000 {
            return Err(Stop::Interrupted);
        }
        Ok(mono)
    }
}

fn metrics(file: &str) -> Option<String> {
    let mut text = String::new();
    File::open(file)
        .ok()?
        .take(32_769)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= 32_768).then_some(text)
}

fn metric(data: &Option<String>, prefix: &str) -> String {
    data.as_deref()
        .and_then(|t| t.lines().find_map(|s| s.strip_prefix(prefix)))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .map_or_else(|| "null".to_owned(), |v| v.to_string())
}

fn run(config: Config) -> Result<(), Stop> {
    let clock = Clock::new()?;
    let cpu_start = clock_ns(libc::CLOCK_PROCESS_CPUTIME_ID)?;
    let source = Source::attach()?;
    let mut window = Window::default();
    let mut projected = source.sample(&mut window, config.startup, &clock)?;
    let first = clock.elapsed()?;
    let mut prev = first;
    let mut changes = 0u32;
    let interval = Duration::from_millis(u64::from(config.interval_ms));
    for _ in 1..config.samples {
        std::thread::sleep(interval);
        let sample = source.sample(&mut window, config.startup, &clock)?;
        let stamp = clock.elapsed()?;
        if stamp.saturating_sub(prev) > u64::from(config.interval_ms) * 1_000_000 + 250_000_000 {
            return Err(Stop::Interrupted);
        }
        if sample != projected {
            changes += 1;
        }
        projected = sample;
        prev = stamp;
    }
    let sampling_cpu = clock_ns(libc::CLOCK_PROCESS_CPUTIME_ID)?
        .checked_sub(cpu_start)
        .ok_or(Stop::Clock)?;
    let prerequisite = match projected.prerequisite {
        Registration::Packet => "ps",
        Registration::Circuit => "cs",
        Registration::Wait => "wait",
    };
    let memory = metrics("/proc/self/smaps_rollup");
    let status = metrics("/proc/self/status");
    let rss = metric(&memory, "Rss:");
    let pss = metric(&memory, "Pss:");
    let voluntary = metric(&status, "voluntary_ctxt_switches:");
    let involuntary = metric(&status, "nonvoluntary_ctxt_switches:");
    let elapsed = clock.elapsed()?;
    let cpu = clock_ns(libc::CLOCK_PROCESS_CPUTIME_ID)?;
    println!(
        concat!(
            "{{\"contract\":1,\"result\":\"OBSERVED\",\"sample_only\":true,\"same_run\":true,",
            "\"samples\":{},\"interval_ms\":{},\"state_reads\":{},\"sim2_reads\":{},",
            "\"mm_registration\":{},\"access_technologies\":{},\"prerequisite\":\"{}\",",
            "\"changes\":{},\"first_sample_us\":{},\"elapsed_us\":{},",
            "\"process_cpu_ns\":{},\"sampling_cpu_ns\":{},\"rss_kib\":{},\"pss_kib\":{},",
            "\"voluntary_switches\":{},\"involuntary_switches\":{}}}"
        ),
        config.samples,
        config.interval_ms,
        3 * config.samples,
        2 * config.samples,
        projected.registration,
        projected.access_technologies,
        prerequisite,
        changes,
        first / 1000,
        elapsed / 1000,
        cpu,
        sampling_cpu,
        rss,
        pss,
        voluntary,
        involuntary
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .take(8)
        .map(|s| s.into_string().map_err(|_| Stop::Usage))
        .collect();
    let result = args.and_then(|a| parse(&a)).and_then(run);
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // Only a fixed enum is emitted. Never include bytes from either
            // kernel file, arguments, file metadata or identifiers.
            eprintln!("{{\"contract\":1,\"result\":\"REFUSED\",\"error\":\"{error:?}\"}}");
            ExitCode::from(error.code())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_bounded_invocations() {
        let args = |line: &str| {
            line.split_ascii_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let valid = "--n084 --startup-ms 17 --samples 5 --interval-ms 1000";
        assert_eq!(
            parse(&args(valid)),
            Ok(Config {
                startup: 17,
                samples: 5,
                interval_ms: 1000
            })
        );
        for text in [
            "",
            "--n084",
            "--file path",
            &valid.replace("17", "0"),
            &valid.replace("17", "4294967296"),
            &valid.replace("17", "+17"),
            &valid.replace("17", "017"),
            &valid.replace("5 ", "32 "),
            &valid.replace("1000", "249"),
            &valid.replace("1000", "2001"),
            &format!("{valid} extra"),
        ] {
            assert_eq!(parse(&args(text)), Err(Stop::Usage));
        }
    }
    #[test]
    fn process_clock_and_metrics_do_not_contain_personal_content() {
        let t = clock_ns(libc::CLOCK_PROCESS_CPUTIME_ID).unwrap();
        assert!(clock_ns(libc::CLOCK_PROCESS_CPUTIME_ID).unwrap() >= t);
        let input = Some("Rss: 100 kB\nPss: 77 kB\nOperation: synthetic\n".into());
        assert_eq!(metric(&input, "Rss:"), "100");
        assert_eq!(metric(&input, "Pss:"), "77");
        assert_eq!(metric(&input, "Operation:"), "null");
    }
}
