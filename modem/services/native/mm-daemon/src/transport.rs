//! One durable journal for all operations. Service builds accept only the
//! selected n084 devices. Datagrams exist only in the private test profile.
use crate::{nodes::Nodes, source::Witness, wire::Wire};
use a22x_n084_io::Delivery;
#[cfg(not(feature = "service"))]
use a22x_telephony::subscription::Slot;
use a22x_telephony::{subscription::Binding, Error};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
#[cfg(not(feature = "service"))]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[cfg(not(feature = "service"))]
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims_cp_transport.rs"]
pub(crate) mod control;
#[cfg(all(test, not(feature = "service")))]
#[path = "home_journal_tests.rs"]
mod home_journal_tests;

#[cfg(all(test, feature = "service", not(feature = "guest")))]
#[path = "ims_iface_transport_tests.rs"]
mod ims_iface_transport_tests;

type Result<T> = std::result::Result<T, Error>;

/// Two consistent anonymous n086 control reads. This is a local template
/// observation only. It cannot confer permission to interrupt a PDN.
#[cfg(not(feature = "guest"))]
#[derive(PartialEq, Eq)]
pub(crate) struct Template {
    pub owner: Binding,
    pub run_ns: u64,
    pub revision: u32,
    pub control: a22x_profile_primary::Control,
}

#[cfg(not(feature = "guest"))]
impl Template {
    pub(crate) fn confirm(self, fresh: Self) -> Result<Self> {
        (self == fresh).then_some(fresh).ok_or(Error::Stale)
    }

    pub(crate) fn parse(owner: Binding, run_ns: u64, raw: &[u8]) -> Result<Self> {
        if owner.slot != a22x_telephony::subscription::Slot::One
            || owner.generation == 0
            || run_ns == 0
        {
            return Err(Error::Stale);
        }
        let revision = a22x_n084_io::apn_idle(raw).ok_or(Error::Protocol)?;
        let control = a22x_profile_primary::Control::parse(raw)?;
        Ok(Self {
            owner,
            run_ns,
            revision,
            control,
        })
    }
}
fn bad(_: io::Error) -> Error {
    Error::Protocol
}

pub const MARKER_BYTES: usize = 40;

#[allow(dead_code)]
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpKind {
    Generic = 0,
    HomeBegin = 1,
    Secondary = 2,
    Interface = 3,
    ImsCp = 4,
    DataSetup = 5,
    DataSwitch = 6,
    DataStore = 7,
    DataNm = 8,
    Ussd = 9,
    DataEnable = 10,
    ImsAttach = 11,
    ImsVoice = 12,
    ImsUssi = 13,
    ImsNetwork = 14,
    ImsControl = 15,
    ProfileLookup = 16,
    ProfileHomeBegin = 17,
    ProfilePair = 18,
    ProfileAttach = 19,
    ProfileSubmit = 20,
    VoiceInventory = 21,
    CsDial = 22,
    CsAnswer = 23,
    CsHangup = 24,
    SmsSubmit = 25,
    SmsAck = 26,
    VoiceManagement = 27,
    RecoveryLab = 28,
    ImsAccess = 29,
    // These retain the Generic fence. Neither is a shared access query.
    AudioFocus = 30,
    AudioTone = 31,
}

impl OpKind {
    /// A record which has to survive the loss of power. The sound commands of
    /// a call are not among them: the modem which had them has lost its power
    /// as well. An end of this process alone leaves the record in place. On
    /// 24.12.2026 the wait for the disk took the whole time of a command.
    fn durable(self) -> bool {
        self != Self::ImsCp
    }

    /// Mobile data: its link, its lane, its choice and NetworkManager.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn data(self) -> bool {
        matches!(
            self,
            Self::DataSetup | Self::DataSwitch | Self::DataStore | Self::DataNm
        )
    }

    /// The attach profile of a SIM and the lookup of its home network.
    fn profile(self) -> bool {
        matches!(
            self,
            Self::HomeBegin
                | Self::Secondary
                | Self::ProfileLookup
                | Self::ProfileHomeBegin
                | Self::ProfilePair
                | Self::ProfileAttach
                | Self::ProfileSubmit
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    pub tag: u64,
    pub owner: Binding,
    pub op: OpKind,
    prefix: [u8; MARKER_BYTES],
}
#[cfg(not(feature = "guest"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Exclusive {
    pub(crate) attempt: Attempt,
    file: MarkerId,
}
#[cfg(not(feature = "guest"))]
pub(crate) type HomeClaim = Exclusive;

#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) enum Secondary {
    Inspect(
        a22x_sim_settings::start::Request,
        a22x_profile_service::Observation,
    ),
    Normal(
        a22x_profile_primary::secondary::normal::Grant,
        a22x_profile_service::Observation,
    ),
}

// Configure spans MM turns. Keep the identity obtained from the original
// open file with the transport that owns the directory lock.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[derive(Clone, Copy)]
struct InterfaceClaim {
    attempt: Attempt,
    file: MarkerId,
    serial: u64,
}

type MarkerId = (u64, u64, i64, i64);
fn identity(meta: &std::fs::Metadata) -> MarkerId {
    (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
}
impl Attempt {
    pub(crate) fn with_op(tag: u64, owner: Binding, serial: u64, part: u8, op: OpKind) -> Self {
        let mut prefix = [0; MARKER_BYTES];
        prefix[..6].copy_from_slice(b"MMIO02");
        prefix[6] = owner.slot.number();
        prefix[7] = part;
        prefix[8] = op as u8;
        prefix[16..24].copy_from_slice(&owner.generation.to_le_bytes());
        prefix[24..32].copy_from_slice(&tag.to_le_bytes());
        prefix[32..40].copy_from_slice(&serial.to_le_bytes());
        Self {
            tag,
            owner,
            op,
            prefix,
        }
    }

    #[cfg(test)]
    fn new(tag: u64, owner: Binding, serial: u64, part: u8) -> Self {
        Self::with_op(tag, owner, serial, part, OpKind::Generic)
    }

    #[cfg(test)]
    pub(crate) fn fixture(tag: u64, owner: Binding, serial: u64, part: u8) -> Self {
        Self::new(tag, owner, serial, part)
    }

    #[cfg(all(test, not(feature = "service")))]
    pub(crate) fn fixture_op(tag: u64, owner: Binding, serial: u64, part: u8, op: OpKind) -> Self {
        Self::with_op(tag, owner, serial, part, op)
    }

    pub(crate) fn matches_serial(&self, serial: u64) -> bool {
        self.tag != 0 && *self == Self::with_op(self.tag, self.owner, serial, 0, self.op)
    }
}
pub enum Output<'a> {
    Dial(&'a str),
    /// An emergency number on a line without a network.
    Help(&'a str),
    Answer(Option<VoiceCut>),
    Hangup(Option<VoiceCut>),
    Inventory,
    Lookup,
    Submit {
        centre: &'a [u8],
        tpdu: &'a [u8],
        number: u8,
        total: u8,
    },
    Ussd(&'a [u8; 185], Option<u32>),
    Tone(a22x_audio_core::Signal),
    Pair(&'a [u8; 85], VoiceCut),
    #[cfg(not(feature = "guest"))]
    ModeGet,
    #[cfg(not(feature = "guest"))]
    NrConfigGet,
    #[cfg(not(feature = "guest"))]
    ModeSet(a22x_n084_io::Networks),
    #[cfg(not(feature = "guest"))]
    HomeBegin(File, &'a [u8; 168]),
    #[cfg(not(feature = "guest"))]
    InitialSubmit(File, &'a [u8; 320]),
    Ack {
        sequence: u32,
        row: &'a [u8],
    },
}
/// Requests of the user which concern the card or the radio itself. They
/// also have to work while a card is locked and has no subscription yet, so
/// they carry the slot and not a subscription's binding.
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) enum Control<'a> {
    /// The 19 bytes for the first card. The kernel takes a code for the
    /// second card only through its own node.
    Pin(&'a [u8]),
    Radio(a22x_n084_io::Slot, a22x_n084_io::Power),
    Networks(a22x_n084_io::Slot, a22x_n084_io::Networks),
    ReadNetworks(a22x_n084_io::Slot),
    SecondService(a22x_n084_io::Service),
    SecondIdentity,
    ImsClose(a22x_n084_io::Slot),
    FirstIdentity,
    SecondAttach(&'a [u8; 320]),
    Attach(&'a [u8; 320]),
}

/// SEC has one sequence space for both slots, separate from CALLS.
/// Even an unrelated row intervenes between two USSD verdicts.
#[derive(Clone, Copy)]
pub enum SecFrame {
    Indication,
    Verdict,
    Management(u16),
    /// An answer, a verdict or a notice of the supplementary services.
    LineService,
    /// The modem has missed the packets of the running call for some time.
    Silence,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VoiceCut {
    pub calls: u32,
    pub sec: u32,
}

pub struct Event {
    pub sec: Option<SecFrame>,
    pub owner: Binding,
    pub tag: u64,
    pub kind: u8,
    pub command: u16,
    pub sequence: u32,
    pub stamp_ms: u32,
    pub data: Vec<u8>,
}
pub enum Configuration<'a> {
    #[cfg(not(feature = "service"))]
    Datagram(&'a Path),
    #[cfg_attr(feature = "guest", allow(dead_code))]
    N084(&'a Path, &'a Nodes, u64),
}
enum Endpoint {
    #[cfg(not(feature = "service"))]
    Datagram(UnixDatagram),
    Device(Box<Wire>),
    #[cfg(all(test, feature = "service", not(feature = "guest")))]
    JournalOnly(Binding),
}

pub struct Transport {
    directory: File,
    root: PathBuf,
    endpoint: Endpoint,
    epoch: u32,
    next: u32,
    stopped: bool,
    /// The stop belongs to an effect of the data side alone, which can end
    /// it by starting again.
    #[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
    data_stop: bool,
    /// Tags of the markers of this run not yet settled, and how many were
    /// reserved and how many control writes went out without one: the
    /// power hold keeps the phone awake while results are pending.
    open: std::collections::BTreeMap<u64, OpKind>,
    reserved: u64,
    #[cfg_attr(feature = "guest", allow(dead_code))]
    untracked: u64,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    interface: Option<InterfaceClaim>,
    /// Trial: a registration goes on beside a call of the other line.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    beside: bool,
}
impl Transport {
    pub fn attach(config: Configuration<'_>, uid: u32, epoch: u32) -> Result<Self> {
        let root = *match &config {
            #[cfg(not(feature = "service"))]
            Configuration::Datagram(root) => root,
            Configuration::N084(root, ..) => root,
        };
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(root)
            .map_err(bad)?;
        let metadata = directory.metadata().map_err(bad)?;
        if metadata.uid() != uid || metadata.mode() & 0o7777 != 0o700 {
            return Err(Error::Protocol);
        }
        directory.try_lock().map_err(|_| Error::InProgress)?;
        // An unacknowledged effect from any earlier connection means the
        // new owner has no basis to permit another write, even on a new SIM.
        for entry in root.read_dir().map_err(bad)? {
            if entry
                .map_err(bad)?
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"pending.")
            {
                return Err(Error::InProgress);
            }
        }
        let endpoint = match config {
            Configuration::N084(_, nodes, run) => {
                Endpoint::Device(Box::new(Wire::new(nodes.clone(), run, root, uid)?))
            }
            #[cfg(not(feature = "service"))]
            Configuration::Datagram(_) => {
                let target = root.join("peer.sock");
                let meta = target.symlink_metadata().map_err(bad)?;
                if !meta.file_type().is_socket() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
                    return Err(Error::Protocol);
                }
                let path = root.join(format!("mm-{epoch}.sock"));
                let peer = UnixDatagram::bind(&path).map_err(bad)?;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                    .map_err(bad)?;
                peer.connect(target).map_err(bad)?;
                peer.set_nonblocking(true).map_err(bad)?;
                Endpoint::Datagram(peer)
            }
        };
        Ok(Self {
            directory,
            root: root.into(),
            endpoint,
            epoch,
            next: 0,
            stopped: false,
            data_stop: false,
            open: Default::default(),
            reserved: 0,
            untracked: 0,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            interface: None,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            beside: false,
        })
    }

    fn marker(&self, tag: u64) -> PathBuf {
        self.root.join(format!("pending.{tag:016x}"))
    }

    #[cfg(not(feature = "service"))]
    pub fn private_datagram(&self) -> bool {
        matches!(&self.endpoint, Endpoint::Datagram(_))
    }
    // n084/n086 calls_write accepts at most 30 bytes after dial[1] and
    // the space, including an optional leading '+'. The public MM draft
    // has a different limit. Validate before allocating a send ticket.
    pub fn check_dial(&self, number: &str) -> Result<()> {
        if matches!(self.endpoint, Endpoint::Device(_)) && number.len() > 30 {
            return Err(Error::InvalidArgs);
        }
        Ok(())
    }

    pub fn ready(&self) -> Result<()> {
        if self.stopped {
            Err(Error::InProgress)
        } else {
            Ok(())
        }
    }

    /// A running owner can still be awaiting an unrelated completion.
    /// Check the locked directory before reserving a new effect.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn journal_idle(&self) -> Result<()> {
        self.journal_check(None)
    }

    /// For a change of the data line during a call. The call keeps its audio
    /// lease and the record of its IMS session: both describe the call which
    /// is up and no write which is on its way. Nothing else may be open.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn journal_in_call(&self) -> Result<()> {
        const CALL: [OpKind; 2] = [OpKind::AudioFocus, OpKind::ImsVoice];
        if self.journal_only(&CALL, None)? {
            Ok(())
        } else {
            Err(Error::InProgress)
        }
    }

    /// Before the first dial over the circuit path. The draft itself already
    /// holds the audio lease of its line, reserved when it was published. That
    /// lease is local and covers no modem write, so exactly this record may
    /// stand beside the dial. Any other record still refuses it.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn journal_idle_beside(&self, owner: Binding, lease: Option<Attempt>) -> Result<()> {
        let Some(lease) = lease else {
            return self.journal_check(None);
        };
        if lease.op != OpKind::AudioFocus || lease.owner != owner {
            return Err(Error::InProgress);
        }
        let file = identity(&self.check_marker(lease)?);
        self.journal_check(Some(Exclusive {
            attempt: lease,
            file,
        }))
    }

    // HOME must remain the only unresolved write on this transport across
    // the reserve, kernel handoff, and final observation. A prefix alone
    // cannot identify our reservation.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn journal_home(&self, claim: HomeClaim) -> Result<()> {
        self.confirm_exclusive(claim, a22x_n084_io::Slot::One, OpKind::HomeBegin)
    }

    #[cfg(not(feature = "guest"))]
    fn confirm_exclusive(
        &self,
        claim: Exclusive,
        slot: a22x_n084_io::Slot,
        op: OpKind,
    ) -> Result<()> {
        let attempt = claim.attempt;
        let serial = u64::from_le_bytes(
            attempt.prefix[32..40]
                .try_into()
                .map_err(|_| Error::Protocol)?,
        );
        if attempt.op != op
            || attempt.owner.slot != slot
            || attempt.owner.generation == 0
            || attempt.tag >> 32 != u64::from(self.epoch)
            || attempt.tag as u32 != self.next
            || self.next == 0
            || serial == 0
            || !attempt.matches_serial(serial)
        {
            return Err(Error::Stale);
        }
        self.journal_check(Some(claim))
    }

    #[cfg(not(feature = "guest"))]
    fn journal_check(&self, expected: Option<Exclusive>) -> Result<()> {
        self.ready()?;
        let locked = self.directory.metadata().map_err(bad)?;
        let same = || -> Result<()> {
            let path = self.root.symlink_metadata().map_err(bad)?;
            if !path.is_dir()
                || path.mode() & 0o7777 != 0o700
                || (path.dev(), path.ino(), path.uid())
                    != (locked.dev(), locked.ino(), locked.uid())
            {
                return Err(Error::Stale);
            }
            Ok(())
        };
        same()?;
        let mut found = false;
        for entry in self.root.read_dir().map_err(bad)? {
            let entry = entry.map_err(bad)?;
            if !entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"pending.")
            {
                continue;
            }
            let claim = expected.ok_or(Error::InProgress)?;
            let a = claim.attempt;
            if found || entry.path() != self.marker(a.tag) {
                return Err(Error::InProgress);
            }
            if identity(&self.check_marker(a)?) != claim.file {
                return Err(Error::Stale);
            }
            found = true;
        }
        if found != expected.is_some() {
            return Err(Error::Stale);
        }
        same()
    }

    /// The durable prefix contains no subscriber identity, text or destination.
    /// This guard precedes both borrowing a TPDU and issuing a voice command.
    #[cfg(any(test, not(feature = "guest")))]
    pub fn reserve(&mut self, owner: Binding, serial: u64, part: u8) -> Result<Attempt> {
        self.reserve_op(owner, serial, part, OpKind::Generic)
    }

    pub fn reserve_op(
        &mut self,
        owner: Binding,
        serial: u64,
        part: u8,
        op: OpKind,
    ) -> Result<Attempt> {
        self.reserve_marker(owner, serial, part, op)
            .map(|(attempt, _)| attempt)
    }

    #[cfg(not(feature = "guest"))]
    pub(crate) fn reserve_home(&mut self, owner: Binding, serial: u64) -> Result<HomeClaim> {
        if owner.slot != a22x_n084_io::Slot::One {
            return Err(Error::Stale);
        }
        self.reserve_exclusive(owner, serial, OpKind::HomeBegin)
    }

    #[cfg(not(feature = "guest"))]
    fn reserve_exclusive(&mut self, owner: Binding, serial: u64, op: OpKind) -> Result<Exclusive> {
        if owner.generation == 0 || serial == 0 {
            return Err(Error::Stale);
        }
        self.journal_idle()?;
        let (attempt, file) = self.reserve_marker(owner, serial, 0, op)?;
        self.stopped = true;
        let claim = Exclusive {
            attempt,
            file: identity(&file.metadata().map_err(bad)?),
        };
        self.stopped = false;
        Ok(claim)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn owner_epoch(&self) -> u32 {
        self.epoch
    }
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn reserve_secondary(&mut self, owner: Binding, serial: u64) -> Result<Exclusive> {
        if owner.slot != a22x_n084_io::Slot::Two || owner.generation == u64::MAX {
            return Err(Error::Stale);
        }
        self.reserve_exclusive(owner, serial, OpKind::Secondary)
    }

    /// Only a definite local outcome retires the journal entry. The separate
    /// boot-scoped claim remains spent even if the driver never reports
    /// registration. No local acceptance becomes a modem response.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn finish_secondary(
        &mut self,
        claim: Exclusive,
        command: Option<Secondary>,
    ) -> Result<bool> {
        let (owner, tag) = (claim.attempt.owner, claim.attempt.tag);
        if self
            .confirm_exclusive(claim, a22x_n084_io::Slot::Two, OpKind::Secondary)
            .is_err()
        {
            self.unknown();
            return Err(Error::Aborted);
        }
        let written = if let Some(cmd) = command {
            let current = match &cmd {
                Secondary::Inspect(r, _) => (r.query.binding, r.query.owner_epoch),
                Secondary::Normal(g, _) => (g.binding, g.owner_epoch),
            };
            if current != (owner, self.epoch) {
                false
            } else {
                let result = match &mut self.endpoint {
                    Endpoint::Device(w) => w.secondary(owner, tag, cmd),
                    #[cfg(test)]
                    Endpoint::JournalOnly(_) => Err(Error::Unsupported),
                };
                match result {
                    Ok(Delivery::Unknown) => {
                        self.data_unknown();
                        return Err(Error::Aborted);
                    }
                    Ok(Delivery::Written) => true,
                    Err(_) => false,
                }
            }
        } else {
            false
        };
        self.settle_exclusive(claim)?;
        Ok(written)
    }

    /// Our queries can overlap a call or a message, whose markers stay until
    /// the modem has answered. They never overlap an exclusive claim, which
    /// must remain the last reservation of this transport.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn access_allowed(&self) -> Result<bool> {
        self.access_beside(false)
    }

    /// A draft and its call hold the audio focus of the line. That record is
    /// local and covers no modem write, so the question for the serving cell,
    /// which changes nothing, may stand beside it. Nothing else may.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn access_beside(&self, focus: bool) -> Result<bool> {
        const SHARED: [OpKind; 15] = [
            OpKind::ImsCp,
            OpKind::Ussd,
            OpKind::ImsAttach,
            OpKind::ImsVoice,
            OpKind::ImsUssi,
            OpKind::ImsNetwork,
            OpKind::ImsControl,
            OpKind::VoiceInventory,
            OpKind::CsDial,
            OpKind::CsAnswer,
            OpKind::CsHangup,
            OpKind::SmsSubmit,
            OpKind::SmsAck,
            OpKind::VoiceManagement,
            OpKind::ImsAccess,
        ];
        self.journal_only(&SHARED, focus.then_some(OpKind::AudioFocus))
    }

    /// Whether every open record is one of these.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn journal_only(&self, allowed: &[OpKind], also: Option<OpKind>) -> Result<bool> {
        use std::io::Read;
        self.ready()?;
        if self.interface.is_some() {
            return Ok(false);
        }
        for entry in self.root.read_dir().map_err(bad)? {
            let entry = entry.map_err(bad)?;
            if !entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"pending.")
            {
                continue;
            }
            let mut prefix = [0; MARKER_BYTES];
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(entry.path())
                .and_then(|mut f| f.read_exact(&mut prefix))
                .map_err(bad)?;
            if !allowed
                .iter()
                .chain(also.iter())
                .any(|&op| op as u8 == prefix[8])
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// False if the port or the journal is busy. Nothing was written then.
    /// The answer is a separate observation, so the marker only covers the
    /// local write. These are queries, and two reports which ims.py repeats
    /// after every lost registration.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn access_query(
        &mut self,
        owner: Binding,
        serial: u64,
        query: &a22x_ims_access::Query<'_>,
        keep: bool,
        expires: u64,
    ) -> Result<bool> {
        if !self.query_quiet(query)? {
            return Ok(false);
        }
        let marker = self.reserve_op(owner, serial, 0, OpKind::ImsAccess)?;
        let result = match &mut self.endpoint {
            Endpoint::Device(w) => w.access_query(marker, query, keep, expires),
            #[cfg(test)]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
        };
        if matches!(result, Ok(Delivery::Unknown)) {
            self.unknown();
            return Err(Error::Aborted);
        }
        self.settle(marker)?;
        result.map(|_| true)
    }

    /// One read of a SIM file, journaled like the other queries. False if
    /// the port or the journal is busy: nothing was written then.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn file_query(
        &mut self,
        owner: Binding,
        serial: u64,
        body: &[u8; a22x_n084_io::SIM_READ],
        expires: u64,
    ) -> Result<bool> {
        if !self.access_quiet()? {
            return Ok(false);
        }
        let marker = self.reserve_op(owner, serial, 0, OpKind::ImsAccess)?;
        let result = match &mut self.endpoint {
            Endpoint::Device(w) => w.file_query(marker, body, expires),
            #[cfg(test)]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
        };
        if matches!(result, Ok(Delivery::Unknown)) {
            self.unknown();
            return Err(Error::Aborted);
        }
        self.settle(marker)?;
        result.map(|_| true)
    }

    /// One request of a supplementary service, journaled like the queries.
    /// The marker covers the local write only. What the network made of it
    /// is known from the answer, and never repeated without one.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn line_service(
        &mut self,
        owner: Binding,
        serial: u64,
        request: &a22x_line_services::wire::Request,
        expires: u64,
    ) -> Result<bool> {
        if !self.access_quiet()? {
            return Ok(false);
        }
        let marker = self.reserve_op(owner, serial, 0, OpKind::ImsAccess)?;
        let result = match &mut self.endpoint {
            Endpoint::Device(w) => w.line_service(marker, request, expires),
            #[cfg(test)]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
        };
        if matches!(result, Ok(Delivery::Unknown)) {
            self.unknown();
            return Err(Error::Aborted);
        }
        self.settle(marker)?;
        result.map(|_| true)
    }

    /// Check before spending a serial number and two directory syncs.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn access_quiet(&self) -> Result<bool> {
        Ok(self.line_quiet()? && self.access_allowed()?)
    }

    /// The same for one query of the registration owner.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn query_quiet(&self, query: &a22x_ims_access::Query<'_>) -> Result<bool> {
        let cell = matches!(query, a22x_ims_access::Query::Cell);
        Ok(self.line_quiet()? && self.access_beside(cell || self.beside)?)
    }

    /// The queries of a registration may stand beside the lease of the sound
    /// of a call. Only the trial says so.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn go_beside(&mut self, beside: bool) {
        self.beside = beside;
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn line_quiet(&self) -> Result<bool> {
        match &self.endpoint {
            Endpoint::Device(w) => w.access_quiet(),
            #[cfg(test)]
            Endpoint::JournalOnly(_) => Ok(true),
        }
    }

    /// Answers and the equipment receipt, only for the transport's device.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn access_device(&mut self) -> Option<&mut Wire> {
        match &mut self.endpoint {
            Endpoint::Device(w) => Some(w),
            #[cfg(test)]
            Endpoint::JournalOnly(_) => None,
        }
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn reserve_interface(&mut self, owner: Binding, serial: u64) -> Result<Attempt> {
        if let Some(claim) = self.interface {
            self.confirm_interface(claim.attempt, claim.serial)?;
            return Err(Error::InProgress);
        }
        if owner.slot != a22x_telephony::subscription::Slot::Two
            || matches!(owner.generation, 0 | u64::MAX)
            || !(1..=i64::MAX as u64).contains(&serial)
        {
            return Err(Error::Stale);
        }
        self.journal_idle()?;
        let (attempt, file) = self.reserve_marker(owner, serial, 0, OpKind::Interface)?;
        self.stopped = true;
        self.interface = Some(InterfaceClaim {
            attempt,
            file: identity(&file.metadata().map_err(bad)?),
            serial,
        });
        self.stopped = false;
        self.confirm_interface(attempt, serial)?;
        Ok(attempt)
    }

    // The full prefix, transport epoch and the original file must all still
    // name the same operation. Loss of any of them irreversibly fences this
    // transport. A data or message request may have started meanwhile: the
    // setup of an address takes seconds, and its own entry stays its own.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn checked_interface(&mut self, attempt: Attempt, serial: u64) -> Result<MarkerId> {
        if let Some(claim) = self.interface {
            if claim.attempt == attempt
                && attempt.op == OpKind::Interface
                && claim.serial == serial
                && attempt.matches_serial(serial)
                && attempt.tag >> 32 == u64::from(self.epoch)
                && (1..=self.next).contains(&(attempt.tag as u32))
                && self.ready().is_ok()
                && self
                    .check_marker(attempt)
                    .is_ok_and(|file| identity(&file) == claim.file)
            {
                return Ok(claim.file);
            }
        }
        self.unknown();
        Err(Error::Aborted)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn confirm_interface(&mut self, attempt: Attempt, serial: u64) -> Result<()> {
        self.checked_interface(attempt, serial).map(|_| ())
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn interface_wire(&mut self, attempt: Attempt, serial: u64) -> Result<&mut Wire> {
        self.confirm_interface(attempt, serial)?;
        match &mut self.endpoint {
            Endpoint::Device(wire) => Ok(wire),
            #[cfg(test)]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
        }
    }

    /// Everything the next command would be refused for, without any claim.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn interface_ready(
        &mut self,
        owner: Binding,
        sample: a22x_ims_runtime::iface::Sample,
    ) -> Result<()> {
        self.journal_idle()?;
        match &mut self.endpoint {
            Endpoint::Device(wire) => wire.pdn_ready(owner, sample),
            #[cfg(test)]
            Endpoint::JournalOnly(_) => Ok(()),
        }
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn submit_interface(
        &mut self,
        marker: Attempt,
        machine: &mut a22x_ims_runtime::iface::Interface,
        intent: a22x_ims_runtime::iface::Intent,
        sample: a22x_ims_runtime::iface::Sample,
        now: u64,
        expires: u64,
    ) -> Result<a22x_ims_runtime::iface::pdn::Reservation> {
        if marker.owner != intent.binding {
            return Err(Error::Stale);
        }
        self.interface_wire(marker, intent.serial)?
            .submit_pdn(machine, marker.tag, intent, sample, now, expires)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn poll_interface(
        &mut self,
        marker: Attempt,
        machine: &mut a22x_ims_runtime::iface::Interface,
        key: a22x_ims_runtime::iface::pdn::Reservation,
        sample: a22x_ims_runtime::iface::Sample,
        now: u64,
    ) -> Result<Option<a22x_ims_runtime::Outcome>> {
        if marker.owner != key.intent.binding || marker.tag != key.tag {
            return Err(Error::Stale);
        }
        self.interface_wire(marker, key.intent.serial)?
            .poll_pdn(machine, key, sample, now)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn settle_interface(&mut self, attempt: Attempt, serial: u64) -> Result<()> {
        let file = self.checked_interface(attempt, serial)?;
        self.settle_marker(attempt, Some(file))?;
        self.interface = None;
        Ok(())
    }

    fn reserve_marker(
        &mut self,
        owner: Binding,
        serial: u64,
        part: u8,
        op: OpKind,
    ) -> Result<(Attempt, File)> {
        let attempt = self.number(owner, serial, part, op)?;
        Ok((attempt, self.mark(attempt)?))
    }

    /// The identity of the next write, without its record.
    fn number(&mut self, owner: Binding, serial: u64, part: u8, op: OpKind) -> Result<Attempt> {
        self.ready()?;
        self.next = self.next.checked_add(1).ok_or(Error::TooMany)?;
        let tag = u64::from(self.epoch) << 32 | u64::from(self.next);
        Ok(Attempt::with_op(tag, owner, serial, part, op))
    }

    fn mark(&mut self, attempt: Attempt) -> Result<File> {
        self.ready()?;
        let (tag, op) = (attempt.tag, attempt.op);
        self.stopped = true;
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.marker(tag))
            .map_err(bad)?;
        marker.write_all(&attempt.prefix).map_err(bad)?;
        if op.durable() {
            marker
                .sync_all()
                .and_then(|_| self.directory.sync_all())
                .map_err(bad)?;
        }
        self.stopped = false;
        self.open.insert(tag, op);
        self.reserved = self.reserved.saturating_add(1);
        Ok(marker)
    }

    /// For the power hold: is a result pending, and the write counters.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn writes(&self) -> (bool, u64, u64) {
        (!self.open.is_empty(), self.reserved, self.untracked)
    }

    pub fn unknown(&mut self) {
        self.stopped = true;
        self.data_stop = false;
    }

    /// An effect of mobile data or of an attach profile has an unknown
    /// result. Nobody may write before the data side has started again. A
    /// stop by anybody else stays what it is.
    pub(crate) fn data_unknown(&mut self) {
        self.data_stop |= !self.stopped;
        self.stopped = true;
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn data_in_doubt(&self) -> bool {
        self.stopped && self.data_stop
    }

    /// The data side starts again and knows nothing of its earlier effects,
    /// as after a start of the service: none of them is repeated, and their
    /// markers are put aside. Every other marker stays. Refused while the
    /// writer is stopped for another reason. `recovery` is the marker of a
    /// reconnect of SIM1, which has the kind of a home network lookup.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn release_data(
        &mut self,
        profiles: bool,
        recovery: Option<u64>,
        mut set_aside: impl FnMut(&Path) -> bool,
    ) -> Result<()> {
        if self.stopped && !self.data_stop {
            return Err(Error::InProgress);
        }
        self.stopped = true;
        let left: Vec<_> = self
            .open
            .iter()
            .filter(|(tag, op)| op.data() || recovery == Some(**tag) || profiles && op.profile())
            .map(|(tag, op)| (*tag, *op))
            .collect();
        for (tag, op) in left {
            if op.profile() {
                self.release_home();
            }
            if !set_aside(&self.marker(tag)) {
                return Err(Error::Aborted);
            }
            self.open.remove(&tag);
        }
        self.directory.sync_all().map_err(bad)?;
        (self.stopped, self.data_stop) = (false, false);
        Ok(())
    }

    fn check_marker(&self, attempt: Attempt) -> Result<std::fs::Metadata> {
        use std::io::Read;
        let path = self.marker(attempt.tag);
        let mut marker = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(bad)?;
        let meta = marker.metadata().map_err(bad)?;
        if !meta.is_file()
            || meta.mode() & 0o7777 != 0o600
            || meta.nlink() != 1
            || meta.len() != MARKER_BYTES as u64
            || meta.uid() != self.directory.metadata().map_err(bad)?.uid()
        {
            return Err(Error::Protocol);
        }
        let mut data = [0; MARKER_BYTES];
        marker.read_exact(&mut data).map_err(bad)?;
        let current = path.symlink_metadata().map_err(bad)?;
        if data != attempt.prefix
            || identity(&meta) != identity(&current)
            || (meta.mode(), meta.nlink(), meta.len(), meta.uid())
                != (
                    current.mode(),
                    current.nlink(),
                    current.len(),
                    current.uid(),
                )
        {
            return Err(Error::Stale);
        }
        Ok(current)
    }

    #[cfg(not(feature = "guest"))]
    fn release_home(&mut self) {
        match &mut self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => {}
            Endpoint::Device(w) => w.release_home(),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => {}
        }
    }

    #[cfg(not(feature = "guest"))]
    pub(crate) fn settle_home(&mut self, claim: HomeClaim) -> Result<()> {
        if claim.attempt.op != OpKind::HomeBegin
            || claim.attempt.owner.slot != a22x_n084_io::Slot::One
        {
            self.unknown();
            return Err(Error::Stale);
        }
        self.release_home();
        self.settle_exclusive(claim)
    }

    #[cfg(not(feature = "guest"))]
    fn settle_exclusive(&mut self, claim: Exclusive) -> Result<()> {
        if self.journal_check(Some(claim)).is_err() {
            self.unknown();
            return Err(Error::Aborted);
        }
        self.settle_marker(claim.attempt, Some(claim.file))
    }

    pub fn settle(&mut self, attempt: Attempt) -> Result<()> {
        #[cfg(not(feature = "guest"))]
        if matches!(attempt.op, OpKind::HomeBegin | OpKind::ProfileHomeBegin) {
            self.release_home();
        }
        self.settle_marker(attempt, None)?;
        match &mut self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => (),
            Endpoint::Device(w) => w.settled(attempt.tag),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => (),
        }
        Ok(())
    }

    fn settle_marker(&mut self, attempt: Attempt, expected: Option<MarkerId>) -> Result<()> {
        let stopped = self.stopped;
        self.stopped = true;
        let current = self.check_marker(attempt)?;
        if expected.is_some_and(|id| id != identity(&current)) {
            return Err(Error::Stale);
        }
        std::fs::remove_file(self.marker(attempt.tag)).map_err(bad)?;
        if attempt.op.durable() {
            self.directory.sync_all().map_err(bad)?;
        }
        self.open.remove(&attempt.tag);
        self.stopped = stopped;
        Ok(())
    }

    pub fn bind(&mut self, owner: Binding, witness: Witness) -> Result<(u32, u32)> {
        match &mut self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            Endpoint::Device(w) => w.bind(owner, witness),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => Ok((0, 0)),
        }
    }
    /// A slot without a usable card, for a call for help. See `Wire::verify`.
    pub(crate) fn bind_help(&mut self, owner: Binding) -> Result<u32> {
        match &mut self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Ok(0),
            Endpoint::Device(w) => w.bind_help(owner),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => Ok(0),
        }
    }
    pub fn interrupt(&mut self, owner: Binding) -> Result<()> {
        match &mut self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Ok(()),
            Endpoint::Device(w) => w.interrupt(owner),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => Ok(()),
        }
    }
    pub fn boundary(&self, owner: Binding, sec: bool, floor: u32) -> Result<u32> {
        match &self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            Endpoint::Device(w) => w.boundary(owner, sec).and_then(|head| {
                if head < floor {
                    Err(Error::Stale)
                } else {
                    Ok(head)
                }
            }),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => Ok(floor),
        }
    }
    pub fn voice_cut(&self, owner: Binding) -> Result<VoiceCut> {
        self.ready()?;
        match &self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            Endpoint::Device(w) => w.voice_cut(owner),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => Ok(VoiceCut { calls: 0, sec: 0 }),
        }
    }
    /// The line of a card, or a slot which is open for a call for help.
    pub(crate) fn confirm_call(&self, owner: Binding) -> Result<()> {
        match &self.endpoint {
            Endpoint::Device(w) if w.helps(owner) => Ok(()),
            _ => self.confirm_line(owner),
        }
    }
    pub fn confirm_line(&self, owner: Binding) -> Result<()> {
        match &self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(expected) => {
                (*expected == owner).then_some(()).ok_or(Error::Stale)
            }
            Endpoint::Device(w) => w.confirm_line(owner),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => Err(Error::Unsupported),
        }
    }
    #[cfg(not(feature = "guest"))]
    pub(crate) fn apn_control(&mut self, owner: Binding) -> Result<Template> {
        self.ready()?;
        match &mut self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            Endpoint::Device(w) => w.apn_control(owner),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => Err(Error::Unsupported),
        }
    }
    pub fn inbox(&self) -> Result<Vec<u8>> {
        match &self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            Endpoint::Device(w) => w.inbox(),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => Err(Error::Unsupported),
        }
    }

    pub fn queued_sec(&self) -> bool {
        match &self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => false,
            Endpoint::Device(w) => w.queued_sec(),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => false,
        }
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn take_registration(&mut self) -> Option<u32> {
        self.ready().ok()?;
        match &mut self.endpoint {
            Endpoint::Device(w) => w.take_registration(),
            #[cfg(test)]
            Endpoint::JournalOnly(_) => None,
        }
    }

    pub fn scan(&mut self) -> Result<()> {
        match &mut self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            Endpoint::Device(w) => w.scan(),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(_) => Ok(()),
        }
    }
    pub fn write(&mut self, attempt: Attempt, op: Output<'_>, deadline: u64) -> Result<Delivery> {
        self.ready()?;
        let result = match &mut self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            Endpoint::Device(w) => w.write(attempt, op, deadline),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(peer) => Self::record(
                peer,
                attempt,
                op,
                (a22x_n084_io::clock()?.monotonic_ns / 1_000_000) as u32,
            ),
        };
        if matches!(result, Ok(Delivery::Unknown)) {
            if attempt.op.profile() {
                self.data_unknown()
            } else {
                self.unknown()
            }
        }
        result
    }
    /// `Ok(false)`: the modem was busy, nothing was sent. An unknown result
    /// stops this transport like any other lost request.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn control(&mut self, request: Control<'_>) -> Result<bool> {
        self.ready()?;
        let sent = match &mut self.endpoint {
            Endpoint::Device(w) => w.control(request),
            #[cfg(test)]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
        };
        if sent.is_ok() {
            self.untracked = self.untracked.saturating_add(1);
        }
        match sent {
            Err(Error::InProgress) => Ok(false),
            Err(e) => Err(e),
            Ok(Delivery::Written) => Ok(true),
            Ok(Delivery::Unknown) => {
                self.unknown();
                Err(Error::Aborted)
            }
        }
    }

    pub fn poll(&mut self) -> Result<Option<Event>> {
        match &mut self.endpoint {
            #[cfg(all(test, feature = "service", not(feature = "guest")))]
            Endpoint::JournalOnly(_) => Err(Error::Unsupported),
            Endpoint::Device(w) => Ok(w.pop()),
            #[cfg(not(feature = "service"))]
            Endpoint::Datagram(peer) => Self::receive(peer),
        }
    }

    #[cfg(not(feature = "service"))]
    fn record(
        peer: &UnixDatagram,
        attempt: Attempt,
        op: Output<'_>,
        stamp_ms: u32,
    ) -> Result<Delivery> {
        let mut data = Vec::with_capacity(256);
        data.extend_from_slice(b"A22TX001");
        data.extend_from_slice(&[0, attempt.owner.slot.number(), 0, 0]);
        data.extend_from_slice(&attempt.owner.generation.to_le_bytes());
        data.extend_from_slice(&attempt.tag.to_le_bytes());
        data.extend_from_slice(&stamp_ms.to_le_bytes());
        data[8] = match op {
            Output::Dial(number) => {
                data.extend_from_slice(number.as_bytes());
                1
            }
            // Only a model: the service has no such peer.
            Output::Help(number) => {
                data.extend_from_slice(number.as_bytes());
                9
            }
            Output::Answer(_) => 2,
            Output::Hangup(_) => 3,
            Output::Inventory => 7,
            Output::Lookup => 4,
            Output::Submit {
                centre,
                tpdu,
                number,
                total,
            } => {
                data[10] = number;
                data[11] = total;
                data.extend_from_slice(centre);
                data.extend_from_slice(tpdu);
                5
            }
            Output::Tone(signal) => {
                let mut frame = [0; 7];
                data.extend_from_slice(signal.encode(&mut frame));
                8
            }
            Output::Pair(body, _) => {
                data.extend_from_slice(body);
                9
            }
            Output::ModeGet
            | Output::NrConfigGet
            | Output::ModeSet(_)
            | Output::HomeBegin(..)
            | Output::InitialSubmit(..)
            | Output::Ack { .. } => return Err(Error::Unsupported),
            Output::Ussd(bytes, _) => {
                data.extend_from_slice(bytes);
                6
            }
        };
        if peer.send(&data).ok() != Some(data.len()) {
            return Ok(Delivery::Unknown);
        }
        Ok(Delivery::Written)
    }

    #[cfg(not(feature = "service"))]
    pub(crate) fn fixture_send(
        &mut self,
        owner: Binding,
        serial: u64,
        code: u8,
        text: &str,
    ) -> Result<()> {
        let Endpoint::Datagram(peer) = &self.endpoint else {
            return Err(Error::Unsupported);
        };
        let mut data = b"A22TX001".to_vec();
        data.extend_from_slice(&[code, owner.slot.number(), 0, 0]);
        data.extend_from_slice(&owner.generation.to_le_bytes());
        data.extend_from_slice(&serial.to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(text.as_bytes());
        peer.send(&data).map(drop).map_err(bad)
    }

    #[cfg(not(feature = "service"))]
    fn receive(peer: &UnixDatagram) -> Result<Option<Event>> {
        let mut buf = [0; 1025];
        let size = match peer.recv(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            n => n.map_err(bad)?,
        };
        if !(36..=1024).contains(&size) || &buf[..8] != b"A22RX001" {
            return Err(Error::Protocol);
        }
        let slot = Slot::try_from(buf[9])?;
        let generation = u64::from_le_bytes(buf[12..20].try_into().unwrap());
        if generation == 0 {
            return Err(Error::Stale);
        }
        let command = u16::from_le_bytes(buf[10..12].try_into().unwrap());
        let sec = match (command, buf[8]) {
            (0x0c08, 3) => Some(SecFrame::Indication),
            (0x8001, 2) if size == 41 && buf[36..39] == [0x0c, 7, 3] => {
                Some(SecFrame::Management(u16::from_le_bytes([buf[39], buf[40]])))
            }
            (0x8001, 2) if buf[36..size].starts_with(&[0x0c, 0x08]) => Some(SecFrame::Verdict),
            _ => None,
        };
        Ok(Some(Event {
            sec,
            owner: Binding { slot, generation },
            kind: buf[8],
            command,
            tag: u64::from_le_bytes(buf[20..28].try_into().unwrap()),
            sequence: u32::from_le_bytes(buf[28..32].try_into().unwrap()),
            stamp_ms: u32::from_le_bytes(buf[32..36].try_into().unwrap()),
            data: buf[36..size].to_vec(),
        }))
    }
}

#[cfg(test)]
mod op_tests {
    use super::*;
    use a22x_telephony::subscription::Slot;

    /// A draft holds the focus of its line from the first moment. Its INVITE
    /// still has to name the serving cell.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn only_the_records_of_a_call_may_stand_beside_a_change_of_the_data_line() {
        let owner = Binding {
            slot: Slot::Two,
            generation: 1,
        };
        let (mut t, _root) = Transport::interface_fixture(owner);
        t.journal_in_call().unwrap();
        let focus = t.reserve_op(owner, 5, 0, OpKind::AudioFocus).unwrap();
        let voice = t.reserve_op(owner, 6, 0, OpKind::ImsVoice).unwrap();
        t.journal_in_call().unwrap();
        assert_eq!(t.journal_idle(), Err(Error::InProgress));
        for (serial, op) in [
            (7, OpKind::CsDial),
            (8, OpKind::CsHangup),
            (9, OpKind::SmsSubmit),
            (10, OpKind::DataSwitch),
            (11, OpKind::Generic),
            (12, OpKind::ImsControl),
        ] {
            let other = t.reserve_op(owner, serial, 0, op).unwrap();
            assert_eq!(t.journal_in_call(), Err(Error::InProgress), "{serial}");
            t.settle(other).unwrap();
        }
        t.settle(focus).unwrap();
        t.settle(voice).unwrap();
        t.journal_idle().unwrap();
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn only_the_cell_may_be_asked_beside_the_audio_focus_of_a_call() {
        use a22x_ims_access::Query;
        let owner = Binding {
            slot: Slot::One,
            generation: 1,
        };
        let (mut t, root) = Transport::interface_fixture(owner);
        let quiet = |t: &Transport, query: &Query<'_>| t.query_quiet(query).unwrap();
        for query in [Query::Cell, Query::Identity, Query::Equipment, Query::Idle] {
            assert!(quiet(&t, &query));
        }
        let focus = t.reserve_op(owner, 1, 0, OpKind::AudioFocus).unwrap();
        assert!(quiet(&t, &Query::Cell));
        for query in [
            Query::Identity,
            Query::Equipment,
            Query::Detached,
            Query::Idle,
        ] {
            assert!(!quiet(&t, &query));
        }
        // A tone or any unknown record still stands alone.
        for (serial, kind) in [(2, OpKind::AudioTone), (3, OpKind::Generic)] {
            let other = t.reserve_op(owner, serial, 0, kind).unwrap();
            assert!(!quiet(&t, &Query::Cell));
            t.settle(other).unwrap();
        }
        // The call's own command does not hinder the question either.
        let voice = t.reserve_op(owner, 4, 0, OpKind::ImsVoice).unwrap();
        assert!(quiet(&t, &Query::Cell));
        t.settle(voice).unwrap();
        t.settle(focus).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    #[test]
    fn audio_markers_distinguish_tone_from_focus_and_keep_the_generic_fence() {
        let owner = Binding {
            slot: Slot::One,
            generation: 1,
        };
        let (mut t, root) = Transport::interface_fixture(owner);
        for (i, (kind, code)) in [
            (OpKind::Generic, 0),
            (OpKind::AudioFocus, 30),
            (OpKind::AudioTone, 31),
        ]
        .into_iter()
        .enumerate()
        {
            let serial = i as u64 + 1;
            let a = t.reserve_op(owner, serial, 0, kind).unwrap();
            let mut prefix = Attempt::new(a.tag, owner, serial, 0).prefix;
            prefix[8] = code;
            assert_eq!(a.prefix, prefix);
            assert!(a.matches_serial(serial));
            assert_eq!(t.access_allowed(), Ok(false));
            assert!(t.journal_idle().is_err());
            for other in [OpKind::Generic, OpKind::AudioFocus, OpKind::AudioTone] {
                let b = Attempt::with_op(a.tag, owner, serial, 0, other);
                assert_eq!(t.check_marker(b).is_ok(), kind == other);
            }
            t.settle(a).unwrap();
            t.journal_idle().unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn marker_prefix_encodes_operation_code_and_preserves_serial_check() {
        let owner = Binding {
            slot: Slot::One,
            generation: 11,
        };
        let home = Attempt::with_op((3 << 32) | 5, owner, 39, 0, OpKind::HomeBegin);
        assert_eq!(home.op, OpKind::HomeBegin);
        assert_eq!(&home.prefix[..6], b"MMIO02");
        assert_eq!(home.prefix[6], 1);
        assert_eq!(home.prefix[7], 0);
        assert_eq!(home.prefix[8], OpKind::HomeBegin as u8);
        assert_eq!(&home.prefix[9..16], &[0; 7]);
        assert_eq!(&home.prefix[16..24], &11u64.to_le_bytes());
        assert_eq!(&home.prefix[24..32], &((3u64 << 32) | 5).to_le_bytes());
        assert_eq!(&home.prefix[32..40], &39u64.to_le_bytes());
        assert!(home.matches_serial(39));
        assert!(!home.matches_serial(40));

        let sms = Attempt::with_op((3 << 32) | 6, owner, 40, 2, OpKind::SmsSubmit);
        assert_eq!(sms.op, OpKind::SmsSubmit);
        assert_eq!(sms.prefix[7], 2);
        assert_eq!(sms.prefix[8], OpKind::SmsSubmit as u8);
        assert!(!sms.matches_serial(40));
    }
}
