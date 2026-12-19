//! Decode the n084 passive ABI. No command path, modem queue or identities.
//! A card witness is private and is never used as a public generation.
use a22x_telephony::{
    passive::{healthy_run, projection, MAX_STATE},
    registration::{CardKey, Observer, Registration, Snapshot, Status, MAX_RECORD},
    subscription::LineState,
};
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Source,
    Epoch,
    Malformed,
    Incoherent,
}
type Result<T> = std::result::Result<T, Fault>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Witness {
    Primary(u32),
    Secondary(CardKey),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Radio {
    pub owner: Witness,
    pub status: LineState,
    pub unlock: u32,
    pub registration: u32,
    pub access: u32,
    pub packet: u32,
    pub quality: (u32, bool),
}

impl Radio {
    fn new(owner: Witness, status: LineState, unlock: u32) -> Self {
        Self {
            owner,
            status,
            unlock,
            registration: 4,
            access: 0,
            packet: 0,
            quality: (0, false),
        }
    }
    pub fn state(self) -> i32 {
        if self.unlock != 1 {
            2
        } else if self.status.registered() {
            8
        } else if self.registration == 2 {
            7
        } else {
            6
        }
    }
}

fn technology(act: u8) -> u32 {
    match act {
        1 => 2,
        2 => 8,
        3 => 16,
        33 => 1 << 14,
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Primary {
    event: u32,
    state: Option<(LineState, u32)>,
}
fn primary_card(raw: &[u8]) -> Result<Primary> {
    let bad = Fault::Malformed;
    let text = std::str::from_utf8(raw)
        .map_err(|_| bad)?
        .strip_suffix('\n')
        .ok_or(bad)?;
    let (a, b) = text.split_once('\n').ok_or(bad)?;
    let row = |line: &str, slot: &str| -> Result<Primary> {
        let mut fields = line.split(' ');
        if fields.next() != Some(slot) {
            return Err(bad);
        }
        let status = fields.next().ok_or(bad)?;
        let number = fields
            .next()
            .and_then(|x| x.strip_prefix("events="))
            .ok_or(bad)?;
        let event = number.parse::<u32>().map_err(|_| bad)?;
        if number != event.to_string() {
            return Err(bad);
        }
        let latest = fields
            .next()
            .and_then(|x| x.strip_prefix("latest="))
            .ok_or(bad)?;
        if (event == 0) != (latest == "NO_REPORT")
            || (latest != status && !matches!(latest, "INIT_COMPLETE" | "PB_INIT_COMPLETE"))
        {
            return Err(bad);
        }
        if let Some(q) = fields.next() {
            let query = q.strip_prefix("query=").ok_or(bad)?;
            if query.is_empty()
                || query.len() > 32
                || !query.bytes().all(|c| c.is_ascii_uppercase() || c == b'_')
                || fields.next().is_some()
            {
                return Err(bad);
            }
        }
        let state = match status {
            "READY" if event > 0 => Some((LineState::Searching, 1)),
            "PIN_REQUIRED" => Some((LineState::Pin, 2)),
            "PUK_REQUIRED" => Some((LineState::Puk, 4)),
            "SIM_LOCK_REQUIRED" | "CARD_BLOCKED" | "LOCK_FD" | "LOCK_PN" | "LOCK_PU"
            | "LOCK_PP" | "LOCK_PC" | "LOCK_SC" => Some((LineState::Pin, 0)),
            "NO_REPORT" | "INSIDE_PF_ERROR" | "CARD_NOT_PRESENT" | "CARD_ERROR" => None,
            _ => return Err(bad),
        };
        Ok(Primary { event, state })
    };
    row(b, "SIM2")?;
    row(a, "SIM1")
}

fn primary(data: &[u8], card: Primary) -> Result<Option<Radio>> {
    let Some((status, unlock)) = card.state else {
        return Ok(None);
    };
    let mut radio = Radio::new(Witness::Primary(card.event), status, unlock);
    if unlock != 1 {
        return Ok(Some(radio));
    }
    // healthy_run has checked duplicates and the integer encodings already.
    let text = std::str::from_utf8(data).map_err(|_| Fault::Malformed)?;
    let field = |name: &str| {
        text.split_ascii_whitespace().find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == name).then_some(value)
        })
    };
    let number = |name: &str| {
        field(name)
            .and_then(|f| f.parse::<u8>().ok())
            .ok_or(Fault::Malformed)
    };
    let registered = number("registered")?;
    let domain = number("domain")?;
    let code = number("state")?;
    let act = number("act")?;
    let scg = number("scg")?;
    if registered & !12 != 0 || scg > 1 {
        return Err(Fault::Malformed);
    }
    let packet = registered & 8 != 0;
    radio.packet = if packet { 2 } else { 1 };
    if registered == 0 {
        radio.registration = 2;
    } else if matches!(domain, 2 | 3) && registered & (1 << domain) != 0 && matches!(code, 2 | 6) {
        (radio.status, radio.registration) = if code == 2 {
            (LineState::Home, 1)
        } else {
            (LineState::Roaming, 5)
        };
        radio.access = technology(act) | if act == 33 && scg == 1 { 1 << 15 } else { 0 };
        let signal = |key: &str| -> Result<i32> {
            field(key)
                .map(|s| s.parse::<i32>().map_err(|_| Fault::Malformed))
                .unwrap_or(Ok(0))
        };
        if let Some(dbm) = [signal("rsrp")?, signal("nr_rsrp")?]
            .into_iter()
            .filter(|v| *v < 0)
            .max()
        {
            radio.quality = (((dbm.clamp(-120, -80) + 120) * 100 / 40) as u32, true);
        }
    }
    // A surviving registration bit with a later report for another
    // unregistered domain does not establish home versus roaming.
    Ok(Some(radio))
}

fn secondary(sample: Snapshot, prerequisite: Registration) -> Option<Radio> {
    let (status, unlock) = match sample.status() {
        Status::Ready => (LineState::Searching, 1),
        Status::Pin => (LineState::Pin, 2),
        Status::Puk => (LineState::Puk, 4),
        Status::Locked | Status::Blocked => (LineState::Pin, 0),
        _ => return None,
    };
    let mut radio = Radio::new(Witness::Secondary(sample.key()), status, unlock);
    if unlock != 1 {
        return Some(radio);
    }
    let view = projection(sample, prerequisite);
    radio.registration = view.registration;
    radio.access = view.access_technologies;
    radio.status = match view.registration {
        1 => LineState::Home,
        5 => LineState::Roaming,
        _ => LineState::Searching,
    };
    radio.packet = sample
        .ps()
        .filter(|d| d.event > sample.key().card_event)
        .map_or(0, |ps| if ps.registered() { 2 } else { 1 });
    Some(radio)
}

/// A source can suppress individual slots. Malformed whole-run evidence
/// invalidates the process, including any previous generation.
pub type Lines = [Option<Radio>; 2];
pub struct Source {
    directory: PathBuf,
    uid: u32,
    first: u32,
    run: Option<u64>,
    last_primary: Option<Primary>,
    observer: Observer,
    clock: std::time::Instant,
}
impl Source {
    pub fn staging(root: &Path, uid: u32, first: u32) -> Result<Self> {
        let directory = root.join("n084");
        let here = directory.symlink_metadata().map_err(|_| Fault::Source)?;
        if first == 0 || !here.is_dir() || here.mode() & 0o777 != 0o700 || here.uid() != uid {
            return Err(Fault::Source);
        }
        Ok(Self {
            directory,
            uid,
            first,
            run: None,
            last_primary: None,
            observer: Observer::default(),
            clock: std::time::Instant::now(),
        })
    }

    fn read(&self, name: &'static str, limit: usize) -> Result<Vec<u8>> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(self.directory.join(name))
            .map_err(|_| Fault::Source)?;
        let node = file.metadata().map_err(|_| Fault::Source)?;
        if !node.is_file()
            || node.nlink() != 1
            || node.uid() != self.uid
            || node.mode() & 0o077 != 0
            || node.len() > limit as u64
        {
            return Err(Fault::Source);
        }
        let mut bytes = Vec::with_capacity(node.len() as usize);
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Fault::Source)?;
        if bytes.len() != node.len() as usize {
            return Err(Fault::Source);
        }
        Ok(bytes)
    }
    fn state(&mut self) -> Result<Vec<u8>> {
        let state = self.read("state", MAX_STATE)?;
        let run = healthy_run(&state, self.first).map_err(|_| Fault::Epoch)?;
        if self.run.is_some_and(|p| p != run) {
            return Err(Fault::Epoch);
        }
        self.run = Some(run);
        Ok(state)
    }
    fn card(&mut self) -> Result<Primary> {
        let current = primary_card(&self.read("sim-card-status", 512)?)?;
        if self.last_primary.is_some_and(|p| {
            current.event < p.event || (current.event == p.event && current.state != p.state)
        }) {
            return Err(Fault::Incoherent);
        }
        self.last_primary = Some(current);
        Ok(current)
    }
    fn second(&mut self) -> Result<(Snapshot, Registration)> {
        let sample =
            Snapshot::parse(&self.read("sim2_v2", MAX_RECORD)?).map_err(|_| Fault::Malformed)?;
        if Some(sample.key().run_ns) != self.run {
            return Err(Fault::Incoherent);
        }
        let now = self
            .clock
            .elapsed()
            .as_nanos()
            .try_into()
            .map_err(|_| Fault::Epoch)?;
        let observed = self
            .observer
            .observe_snapshot(now, sample)
            .map_err(|_| Fault::Incoherent)?;
        Ok((sample, observed))
    }
    pub fn sample(&mut self) -> Result<Lines> {
        self.state()?;
        let first_a = self.card();
        let other_a = self.second();
        let state = self.state()?;
        let first_b = self.card();
        let other_b = self.second();
        self.state()?;
        let one = match (first_a, first_b) {
            (Ok(a), Ok(b)) if a == b => primary(&state, b).ok().flatten(),
            _ => None,
        };
        let two = match (other_a, other_b) {
            (Ok((a, _)), Ok((b, reg))) if a.key() == b.key() => secondary(b, reg),
            _ => {
                self.observer.interrupt();
                None
            }
        };
        Ok([one, two])
    }
}
