//! Sole producer of the legacy SIM1 collector files. No active SIM calls.
#[macro_use]
#[path = "json.rs"]
mod json;
#[path = "files.rs"]
mod files;
#[path = "labels.rs"]
mod labels;
#[path = "render.rs"]
mod render;
use files::{Files, Reader, Stamp, ATR, CURRENT, HISTORY, UICC};
use json::Value;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const FRESH_NS: u64 = 2_500_000_000;
const HEARTBEAT_NS: u64 = 900_000_000;

fn invalid() -> io::Error {
    ErrorKind::InvalidData.into()
}

pub(crate) struct Clock {
    pub ns: u64,
    pub utc: String,
}
impl Clock {
    #[allow(unsafe_code)]
    pub(crate) fn now() -> io::Result<Self> {
        let mut stamp = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: both C calls write into exclusively borrowed, valid C
        // structures. No uninitialized data is read on a failed call.
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut stamp) } != 0
            || stamp.tv_sec < 0
            || !(0..1_000_000_000).contains(&stamp.tv_nsec)
        {
            return Err(invalid());
        }
        let ns = (stamp.tv_sec as u64)
            .checked_mul(1_000_000_000)
            .and_then(|n| n.checked_add(stamp.tv_nsec as u64))
            .ok_or_else(invalid)?;
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| invalid())?;
        let epoch: libc::time_t = time.as_secs().try_into().map_err(|_| invalid())?;
        let mut parts = std::mem::MaybeUninit::<libc::tm>::uninit();
        if unsafe { libc::gmtime_r(&epoch, parts.as_mut_ptr()) }.is_null() {
            return Err(invalid());
        }
        // SAFETY: gmtime_r succeeded and initialized the whole result.
        let t = unsafe { parts.assume_init() };
        let utc = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}+00:00",
            t.tm_year + 1900,
            t.tm_mon + 1,
            t.tm_mday,
            t.tm_hour,
            t.tm_min,
            t.tm_sec,
            time.subsec_millis()
        );
        Ok(Self { ns, utc })
    }
}

pub(crate) struct Layout {
    driver: PathBuf,
    runtime: PathBuf,
    state: PathBuf,
    boot: String,
    uid: u32,
    fixture: bool,
}
impl Layout {
    pub(crate) fn new(root: &Path, uid: u32) -> io::Result<Self> {
        let id = std::fs::read_to_string(root.join("proc/sys/kernel/random/boot_id"))?;
        let boot = id.trim().to_ascii_lowercase();
        if boot.len() != 36
            || !boot.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
        {
            return Err(invalid());
        }
        Ok(Self {
            driver: root.join("sys/kernel/debug/a22x_ccci_runtime_probe"),
            runtime: root.join("run/a22x-sim"),
            state: root.join("var/lib/a22x-sim"),
            boot,
            uid,
            fixture: root != Path::new("/"),
        })
    }

    fn sample(&self, clock: &Clock, state: &Value) -> Value {
        let mut sample = object!("boot_id"=>self.boot.as_str(),"boottime_ns"=>clock.ns,"utc"=>clock.utc.as_str());
        if let Value::Object(fields) = state {
            for (name, value) in fields {
                sample.push(name, value);
            }
        }
        sample
    }

    pub(crate) fn public(&self, clock: &Clock, text: bool) -> String {
        let state = Reader::default().state(&self.driver, self.fixture);
        let mut live = self.sample(clock, &state);
        let mut source = "debugfs";
        if state.text("state") == Some("UNAVAILABLE") {
            source = "UNAVAILABLE";
            if let Some(latest) = Files::new(&self.runtime, self.uid)
                .ok()
                .and_then(|d| d.load(CURRENT).ok())
            {
                if latest.text("boot_id") == Some(self.boot.as_str())
                    && latest
                        .number("boottime_ns")
                        .and_then(|n| clock.ns.checked_sub(n))
                        .is_some_and(|age| age <= FRESH_NS)
                    && latest.text("state").is_some()
                    && latest.text("utc").is_some()
                {
                    live = latest;
                    source = "collector";
                }
            }
        }
        let directory = Files::new(&self.state, self.uid).ok();
        let load = |name| {
            directory
                .as_ref()
                .and_then(|d| d.load(name).ok())
                .unwrap_or_default()
        };
        // A portable BOOT must not assert a historical card identity.
        let result = object!("live"=>live,"source"=>source,"last_verified_identifier_read"=>load(HISTORY),
            "uicc_file_history"=>load(UICC),"atr_history"=>load(ATR),"physical_card_confirmation"=>Value::Null);
        if text {
            render::text(&result)
        } else {
            format!("{result}\n")
        }
    }
}

pub(crate) struct Collector {
    layout: Layout,
    runtime: Files,
    state: Files,
    reader: Reader,
    last: Value,
    uicc: Value,
    atr: Value,
    live: Value,
    stamp: Option<Stamp>,
    written: u64,
}

fn preserve(dir: &Files, live: &Value, history: &mut Value, kind: &str) -> io::Result<()> {
    let Some(instance) = live.text("instance") else {
        return Ok(());
    };
    let (file, latest, saved, confirmed) = match kind {
        "uicc" => (UICC, "last_attempt", "last_success", "FILE_READ"),
        "atr" => (ATR, "last_observation", "last_valid", "VALID"),
        _ => return Err(invalid()),
    };
    let report = live.get(kind);
    let Some(result) = report.text("result") else {
        return Ok(());
    };
    if (kind == "uicc" && !report.flag("apps_sent") && !report.flag("file_sent"))
        || (kind == "atr" && result == "NOT_SENT")
    {
        return Ok(());
    }
    let prior = history.get(latest);
    if prior.get("boot_id") == live.get("boot_id")
        && prior.text("instance") == Some(instance)
        && prior.get("report") == report
    {
        return Ok(());
    }
    let receipt = object!("boot_id"=>live.get("boot_id"),"instance"=>instance,"boottime_ns"=>live.get("boottime_ns"),
        "utc"=>live.get("utc"),"report"=>report);
    let best = if result == confirmed {
        &receipt
    } else {
        history.get(saved)
    };
    let updated = object!(latest=>&receipt,saved=>best);
    dir.write(file, &updated)?;
    *history = updated;
    Ok(())
}

pub(crate) struct Tick {
    pub delay: Duration,
    pub wrote: bool,
    /// The driver's state differs from the previous tick.
    pub changed: bool,
}

impl Collector {
    pub(crate) fn open(layout: Layout) -> io::Result<Self> {
        let runtime = Files::new(&layout.runtime, layout.uid)?;
        let state = Files::new(&layout.state, layout.uid)?;
        state.lock()?;
        runtime.lock()?;
        let last = state.load(HISTORY)?;
        let uicc = state.load(UICC)?;
        let atr = state.load(ATR)?;
        Ok(Self {
            layout,
            runtime,
            state,
            reader: Reader::default(),
            last,
            uicc,
            atr,
            live: Value::Null,
            stamp: None,
            written: 0,
        })
    }

    pub(crate) fn tick(&mut self, clock: &Clock) -> io::Result<Tick> {
        let state = self.reader.state(&self.layout.driver, self.layout.fixture);
        let delay = Duration::from_millis(
            if matches!(
                state.text("state"),
                Some("LIVE" | "RUNTIME_ENDED" | "LIFECYCLE_UNKNOWN" | "NO_ENDPOINTS")
            ) {
                100
            } else {
                250
            },
        );
        if self.live == state
            && clock
                .ns
                .checked_sub(self.written)
                .is_some_and(|age| age < HEARTBEAT_NS)
            && self.stamp.is_some()
            && self.runtime.stamp(CURRENT)? == self.stamp
        {
            return Ok(Tick {
                delay,
                wrote: false,
                changed: false,
            });
        }
        let changed = self.live != state;
        let live = self.layout.sample(clock, &state);
        if let Some(instance) = state.text("instance") {
            if state.get("presence").text("identifier") == Some("READ")
                && (self.last.text("boot_id") != Some(&self.layout.boot)
                    || self.last.text("instance") != Some(instance))
            {
                let record = object!("boot_id"=>self.layout.boot.as_str(),"boottime_ns"=>clock.ns,
                    "utc"=>clock.utc.as_str(),"instance"=>instance,"slot"=>1u64,"identifier"=>"READ");
                self.state.write(HISTORY, &record)?;
                self.last = record;
            }
        }
        preserve(&self.state, &live, &mut self.uicc, "uicc")?;
        preserve(&self.state, &live, &mut self.atr, "atr")?;
        self.runtime.write(CURRENT, &live)?;
        self.stamp = self.runtime.stamp(CURRENT)?;
        self.written = clock.ns;
        self.live = state;
        Ok(Tick {
            delay,
            wrote: true,
            changed,
        })
    }
}
