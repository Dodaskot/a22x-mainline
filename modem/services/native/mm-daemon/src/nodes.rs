//! Fixed n084 endpoints. The service and private fixtures have disjoint roots.
//! No caller can supply a device path, a command string or a file descriptor.
use a22x_n084_io::{read_source, FileName, Slot, Source};
use a22x_telephony::Error;
use std::fs::{File, Metadata, OpenOptions};
use std::io::Read;
#[cfg(not(feature = "service"))]
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Error>;
fn bad(_: std::io::Error) -> Error {
    Error::Aborted
}

/// A read of a record which the kernel is updating right now: it defers the
/// reader (EAGAIN, EBUSY) or a signal cut it short (EINTR). That is a moment,
/// not a lost record: the caller reads again later. Anything else is lost.
fn deferred(e: std::io::Error) -> Error {
    match e.raw_os_error() {
        Some(libc::EAGAIN | libc::EBUSY | libc::EINTR) => Error::InProgress,
        _ => Error::Aborted,
    }
}
fn optional_fault(node: Node, paired: bool, empty: bool, e: std::io::Error) -> Error {
    if node == Node::SecondaryResult {
        deferred(e)
    } else if node == Node::Dual && paired && empty && e.raw_os_error() == Some(libc::EAGAIN) {
        Error::InProgress
    } else {
        bad(e)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity(u64, u64);
fn identity(meta: &Metadata) -> Identity {
    Identity(meta.dev(), meta.ino())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Node {
    State,
    Card,
    Secondary,
    Signal,
    Calls,
    Calls1,
    Sec,
    Inbox2,
    Ack,
    HomeRequest,
    Command,
    SecondaryNr,
    Dual,
    ModeOne,
    ModeTwo,
    NrConfigOne,
    NrConfigTwo,
    Ims2Session,
    Apn,
    SignalLane,
    SecondaryQuery,
    SecondaryResult,
    Reports,
    Equipment,
}
const QUERY: usize = 6;
const RESULT: usize = 7;
const REPORTS: usize = 8;
const EQUIPMENT: usize = 9;
const IMS2_SESSION: usize = 12;
const OPTIONAL_COUNT: usize = 13;

impl Node {
    pub fn calls(slot: Slot) -> Self {
        if slot == Slot::One {
            Self::Calls
        } else {
            Self::Calls1
        }
    }
    fn writable(self) -> bool {
        matches!(
            self,
            Self::Command | Self::Ack | Self::HomeRequest | Self::SecondaryQuery
        )
    }
    fn settings_mode(self) -> Option<u32> {
        match self {
            Self::SecondaryQuery => Some(0o200),
            Self::SecondaryResult => Some(0o400),
            _ => None,
        }
    }
    fn optional(self) -> Option<usize> {
        match self {
            Self::SecondaryNr => Some(0),
            Self::Dual => Some(1),
            Self::ModeOne => Some(2),
            Self::ModeTwo => Some(3),
            Self::Apn => Some(4),
            Self::SignalLane => Some(5),
            Self::SecondaryQuery => Some(QUERY),
            Self::SecondaryResult => Some(RESULT),
            Self::Reports => Some(REPORTS),
            Self::Equipment => Some(EQUIPMENT),
            Self::NrConfigOne => Some(10),
            Self::NrConfigTwo => Some(11),
            Self::Ims2Session => Some(IMS2_SESSION),
            _ => None,
        }
    }
    fn file(self) -> Option<FileName> {
        Some(match self {
            Self::State => FileName::State,
            Self::Card => FileName::SimStatus,
            Self::Secondary => FileName::Sim2,
            Self::Signal
            | Self::SignalLane
            | Self::SecondaryQuery
            | Self::SecondaryResult
            | Self::Reports
            | Self::Equipment
            | Self::SecondaryNr
            | Self::Dual
            | Self::ModeOne
            | Self::ModeTwo
            | Self::NrConfigOne
            | Self::NrConfigTwo
            | Self::Ims2Session => return None,
            Self::Calls | Self::Command => FileName::Calls,
            Self::Calls1 => FileName::Calls1,
            Self::Sec => FileName::Sec,
            Self::Inbox2 => FileName::Inbox2,
            Self::Ack => FileName::Inbox,
            Self::HomeRequest => FileName::HomeRequest,
            Self::Apn => FileName::Apn,
        })
    }
    fn name(self) -> &'static str {
        #[cfg(not(feature = "service"))]
        if self == Self::Command {
            return "command";
        }
        match self {
            Self::SecondaryNr => "sim2_nr_v1",
            Self::Dual => "dual_v1",
            Self::ModeOne => "net_mode1_v1",
            Self::ModeTwo => "net_mode2_v1",
            Self::NrConfigOne => "net_nr_config1_v1",
            Self::NrConfigTwo => "net_nr_config2_v1",
            Self::Ims2Session => "ims2_session_v1",
            Self::SignalLane => "data_lane",
            Self::SecondaryQuery => "sim2_settings_v1",
            Self::SecondaryResult => "sim2_result_v1",
            Self::Reports => "reports",
            Self::Equipment => "ims_me",
            _ => self.file().map_or("sim2_signal_v1", FileName::name),
        }
    }
    fn source(self) -> Option<Source> {
        Some(match self {
            Self::State => Source::State,
            Self::Card => Source::SimStatus,
            Self::Secondary => Source::Sim2,
            Self::SecondaryQuery | Self::SecondaryResult | Self::Reports | Self::Equipment => {
                return None
            }
            Self::SecondaryNr
            | Self::Dual
            | Self::ModeOne
            | Self::ModeTwo
            | Self::NrConfigOne
            | Self::NrConfigTwo
            | Self::Ims2Session
            | Self::SignalLane => return None,
            Self::Calls | Self::Calls1 => Source::Voice,
            Self::Sec => Source::Sec,
            Self::Inbox2 => Source::Sms,
            Self::Command | Self::Ack | Self::HomeRequest | Self::Signal | Self::Apn => {
                return None
            }
        })
    }
}

#[derive(Clone)]
pub struct Nodes {
    #[cfg(not(feature = "service"))]
    root: PathBuf,
    uid: u32,
    optional: [Option<Identity>; OPTIONAL_COUNT],
    dirs: [Identity; 2],
    #[cfg(feature = "service")]
    nodes: [Identity; 10],
}
impl Nodes {
    fn directory(path: &Path, uid: u32) -> Result<Identity> {
        let meta = path.symlink_metadata().map_err(bad)?;
        if !meta.is_dir()
            || meta.uid() != uid
            || meta.mode() & 0o022 != 0
            || path.canonicalize().map_err(bad)? != path
        {
            return Err(Error::Protocol);
        }
        #[cfg(feature = "service")]
        if meta.gid() != 0 {
            return Err(Error::Protocol);
        }
        #[cfg(not(feature = "service"))]
        if meta.mode() & 0o7777 != 0o700 {
            return Err(Error::Protocol);
        }
        Ok(identity(&meta))
    }
    #[cfg(not(feature = "service"))]
    pub fn fixture(path: &Path, uid: u32) -> Result<Self> {
        let root = path.join("n084");
        let dir = Self::directory(&root, uid)?;
        let mut this = Self {
            root,
            uid,
            optional: [None; OPTIONAL_COUNT],
            dirs: [dir; 2],
        };
        this.pin_optional();
        Ok(this)
    }
    /// Pins no node, so every read fails.
    #[cfg(all(test, feature = "service"))]
    pub(crate) fn none() -> Self {
        Self {
            uid: 0,
            optional: [None; OPTIONAL_COUNT],
            dirs: [Identity(0, 0); 2],
            nodes: [Identity(0, 0); 10],
        }
    }
    #[cfg(feature = "service")]
    pub fn system() -> Result<Self> {
        let mut this = Self {
            uid: 0,
            optional: [None; OPTIONAL_COUNT],
            dirs: [Identity(0, 0); 2],
            nodes: [Identity(0, 0); 10],
        };
        this.dirs = [
            Self::directory(&this.parent(Node::State), 0)?,
            Self::directory(&this.parent(Node::Card), 0)?,
        ];
        for (i, node) in [
            Node::State,
            Node::Card,
            Node::Secondary,
            Node::Signal,
            Node::Calls,
            Node::Calls1,
            Node::Sec,
            Node::Inbox2,
            Node::Ack,
            Node::HomeRequest,
        ]
        .into_iter()
        .enumerate()
        {
            let meta = this
                .parent(node)
                .join(node.name())
                .symlink_metadata()
                .map_err(bad)?;
            let id = this.check(node, &meta)?;
            if this.nodes[..i].contains(&id) {
                return Err(Error::Protocol);
            }
            this.nodes[i] = id;
        }
        this.pin_optional();
        Ok(this)
    }
    // Optional on older kernels. Pin only during admission, then recheck
    // the same identity on every successful observation.
    fn pin_optional(&mut self) {
        for node in [
            Node::SecondaryNr,
            Node::Dual,
            Node::ModeOne,
            Node::ModeTwo,
            Node::Apn,
            Node::SignalLane,
            // An unsuitable pair must not retire an earlier endpoint or
            // acquire one of its pinned identities.
            Node::SecondaryQuery,
            Node::SecondaryResult,
            // A missing or unsuitable report source cannot affect any admission.
            Node::Reports,
            Node::Equipment,
            Node::NrConfigOne,
            Node::NrConfigTwo,
            Node::Ims2Session,
        ] {
            let Some(id) = self.identity(node) else {
                continue;
            };
            #[cfg(feature = "service")]
            if self.nodes.contains(&id) {
                continue;
            }
            if self.optional.contains(&Some(id)) {
                continue;
            }
            if let Some(i) = node.optional() {
                self.optional[i] = Some(id);
            }
        }
        if self.optional[QUERY].is_none() || self.optional[RESULT].is_none() {
            self.optional[QUERY] = None;
            self.optional[RESULT] = None;
        }
    }

    fn identity(&self, node: Node) -> Option<Identity> {
        let meta = self
            .parent(node)
            .join(node.name())
            .symlink_metadata()
            .ok()?;
        self.check(node, &meta).ok()
    }
    #[cfg(feature = "service")]
    fn parent(&self, node: Node) -> PathBuf {
        Path::new("/sys/kernel/debug").join(node.file().map_or("a22x_sms", FileName::directory))
    }
    #[cfg(not(feature = "service"))]
    fn parent(&self, _: Node) -> PathBuf {
        self.root.clone()
    }
    fn check(&self, node: Node, meta: &Metadata) -> Result<Identity> {
        let dir = self.dirs[usize::from(node == Node::Card)];
        if meta.dev() != dir.0 || meta.uid() != self.uid || meta.nlink() != 1 {
            return Err(Error::Stale);
        }
        if let Some(mode) = node
            .settings_mode()
            .or((node == Node::Reports).then_some(0o400))
        {
            #[cfg(feature = "service")]
            let gid = 0;
            #[cfg(not(feature = "service"))]
            let gid = self.root.symlink_metadata().map_err(bad)?.gid();
            if !meta.is_file() || meta.gid() != gid || meta.mode() & 0o7777 != mode {
                return Err(Error::Protocol);
            }
            return Ok(identity(meta));
        }
        #[cfg(feature = "service")]
        {
            let mode = if node == Node::HomeRequest {
                0o200
            } else if matches!(
                node,
                Node::Calls | Node::Command | Node::Ack | Node::Apn | Node::SignalLane
            ) {
                0o600
            } else {
                0o400
            };
            if !meta.is_file() || meta.gid() != 0 || meta.mode() & 0o7777 != mode {
                return Err(Error::Protocol);
            }
        }
        #[cfg(not(feature = "service"))]
        {
            let valid = if node.writable() {
                meta.file_type().is_fifo()
            } else {
                meta.is_file()
            };
            let read_only = (matches!(node, Node::State | Node::Sec)
                || node.optional().is_some() && !matches!(node, Node::Apn | Node::SignalLane))
                && meta.mode() & 0o7777 == 0o400;
            if !valid || (!read_only && meta.mode() & 0o7777 != 0o600) {
                return Err(Error::Protocol);
            }
        }
        Ok(identity(meta))
    }
    // Both names and the original directory must still match, including
    // when the consumer needs only one side of the admitted pair.
    fn confirm_settings(&self) -> Result<()> {
        let (Some(query), Some(result)) = (self.optional[QUERY], self.optional[RESULT]) else {
            return Err(Error::Unsupported);
        };
        if self.identity(Node::SecondaryQuery) != Some(query)
            || self.identity(Node::SecondaryResult) != Some(result)
            || Self::directory(&self.parent(Node::SecondaryQuery), self.uid)? != self.dirs[0]
        {
            return Err(Error::Stale);
        }
        Ok(())
    }
    #[cfg(feature = "service")]
    fn pinned(&self, node: Node) -> Identity {
        let endpoint = if node == Node::Command {
            Node::Calls
        } else {
            node
        };
        self.nodes[endpoint as usize]
    }

    pub fn open(&self, node: Node) -> Result<File> {
        if node == Node::Reports {
            return Err(Error::Unsupported);
        }
        self.open_checked(node)
    }

    fn open_checked(&self, node: Node) -> Result<File> {
        if node.optional().is_some_and(|i| self.optional[i].is_none()) {
            return Err(Error::Unsupported);
        }
        if node.settings_mode().is_some() {
            self.confirm_settings()?;
        }
        let dir = self.parent(node);
        if matches!(node, Node::HomeRequest | Node::Reports)
            && Self::directory(&dir, self.uid)? != self.dirs[0]
        {
            return Err(Error::Stale);
        }
        let found = dir.symlink_metadata().map_err(bad)?;
        if !found.is_dir()
            || identity(&found) != self.dirs[usize::from(node == Node::Card)]
            || found.uid() != self.uid
            || found.mode() & 0o022 != 0
        {
            return Err(Error::Stale);
        }
        let target = dir.join(node.name());
        let meta = target.symlink_metadata().map_err(bad)?;
        let expected = self.check(node, &meta)?;
        if node
            .optional()
            .is_some_and(|i| self.optional[i] != Some(expected))
        {
            return Err(Error::Stale);
        }
        #[cfg(feature = "service")]
        if node.optional().is_none() && expected != self.pinned(node) {
            return Err(Error::Stale);
        }
        let file = OpenOptions::new()
            .read(!node.writable())
            .write(node.writable())
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(target)
            .map_err(bad)?;
        if self.check(node, &file.metadata().map_err(bad)?)? != expected {
            return Err(Error::Stale);
        }
        if node.settings_mode().is_some() {
            self.confirm_settings()?;
        }
        if node == Node::HomeRequest {
            self.confirm_home(&file)?;
        }
        Ok(file)
    }

    /// The module's answer to one equipment query. It can be read once, in a
    /// single read of at least 64 bytes. None if this module has no receipt.
    #[cfg(feature = "service")]
    pub(crate) fn equipment(&self, buffer: &mut [u8; 64]) -> Result<Option<usize>> {
        if self.optional[EQUIPMENT].is_none() {
            return Ok(None);
        }
        let mut file = self.open(Node::Equipment)?;
        file.read(buffer).map(Some).map_err(bad)
    }

    pub(crate) fn has_reports(&self) -> bool {
        self.optional[REPORTS].is_some()
    }

    /// Old modules do not have this endpoint. A lost pin, malformed file,
    /// unreadable directory or replacement is never an old module.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims2_session(&self) -> Result<Option<Vec<u8>>> {
        let node = Node::Ims2Session;
        if self.optional[IMS2_SESSION].is_some() {
            return self.read(node).map(Some);
        }
        let dir = self.parent(node);
        if Self::directory(&dir, self.uid)? != self.dirs[0] {
            return Err(Error::Stale);
        }
        match dir.join(node.name()).symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            _ => Err(Error::Stale),
        }
    }

    /// n086 reports_show emits eight rows at most. Each has two decimal
    /// u32s, a four-digit command, three spaces, up to 700 bytes rendered
    /// as at most three characters each, and a newline. No raw read port.
    pub(crate) fn operator_report(
        &self,
        home: a22x_profile_service::Home,
        card: &str,
        state: &str,
    ) -> Option<crate::source::operator::Ring> {
        const LIMIT: usize = 8 * (28 + 700 * 3);
        let id = self.optional[REPORTS]?;
        let node = Node::Reports;
        let file = self.open_checked(node).ok()?;
        #[cfg(not(feature = "service"))]
        let size = file.metadata().ok()?.len();
        let mut bytes = Vec::with_capacity(LIMIT + 1);
        (&file)
            .take(LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        #[cfg(not(feature = "service"))]
        if size != bytes.len() as u64 {
            return None;
        }
        if bytes.len() > LIMIT
            || self.check(node, &file.metadata().ok()?).ok()? != id
            || self.identity(node) != Some(id)
            || Self::directory(&self.parent(node), self.uid).ok()? != self.dirs[0]
        {
            return None;
        }
        crate::source::operator::Ring::parse(home, card, state, &bytes)
    }
    /// Recheck the opened request and its canonical name after open and
    /// again after the live card checks. Transport verifies descriptor flags.
    pub(crate) fn confirm_home(&self, file: &File) -> Result<()> {
        self.confirm_request(Node::HomeRequest, file)
    }

    /// The initial profile uses the write side of the pinned calls node.
    pub(crate) fn confirm_initial(&self, file: &File) -> Result<()> {
        self.confirm_request(Node::Command, file)
    }

    fn confirm_request(&self, node: Node, file: &File) -> Result<()> {
        let id = self.check(node, &file.metadata().map_err(bad)?)?;
        #[cfg(feature = "service")]
        if id != self.pinned(node) {
            return Err(Error::Stale);
        }
        if self.identity(node) != Some(id)
            || Self::directory(&self.parent(node), self.uid)? != self.dirs[0]
        {
            return Err(Error::Stale);
        }
        Ok(())
    }
    /// Validate the freshly read APN descriptor against both the original
    /// directory and its fixed name. Only the typed transport reads its data.
    pub(crate) fn confirm_apn(&self, file: &File) -> Result<()> {
        let parent = self.parent(Node::Apn);
        let pinned = self.optional[Node::Apn.optional().ok_or(Error::Protocol)?]
            .ok_or(Error::Unsupported)?;
        if Self::directory(&parent, self.uid)? != self.dirs[0]
            || self.check(Node::Apn, &file.metadata().map_err(bad)?)? != pinned
            || self.identity(Node::Apn) != Some(pinned)
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn read(&self, node: Node) -> Result<Vec<u8>> {
        self.read_record(node, false)
    }

    /// Only the mode observer may distinguish a deferred seqlock cut
    /// from a missing record. Every other reader retains its own policy.
    #[cfg(not(feature = "guest"))]
    pub(crate) fn mode_pair(&self) -> Result<Vec<u8>> {
        self.read_record(Node::Dual, true)
    }

    fn read_record(&self, node: Node, paired: bool) -> Result<Vec<u8>> {
        if matches!(node, Node::Apn | Node::SecondaryQuery | Node::Equipment) {
            return Err(Error::Unsupported);
        }
        let file = self.open(node)?;
        let limit = match node {
            Node::Dual => 1600,
            Node::SignalLane => 4096,
            Node::SecondaryResult => 512,
            _ => node.source().map_or(512, Source::limit),
        };
        #[cfg(not(feature = "service"))]
        let size = file.metadata().map_err(bad)?.len();
        let data = if let Some(source) = node.source() {
            let mut buf = vec![0; limit];
            let used = read_source(source, file, &mut buf)?;
            buf.truncate(used);
            buf
        } else if node == Node::Signal || node.optional().is_some() {
            let mut buf = Vec::new();
            let mut reader = file.take(limit as u64 + 1);
            let read = reader.read_to_end(&mut buf);
            if node == Node::SecondaryResult {
                let id = self.check(node, &reader.get_ref().metadata().map_err(bad)?)?;
                if Some(id) != self.optional[RESULT] {
                    return Err(Error::Stale);
                }
                self.confirm_settings()?;
            }
            if node == Node::Signal {
                let id = self.check(node, &reader.get_ref().metadata().map_err(bad)?)?;
                if self.identity(node) != Some(id)
                    || Self::directory(&self.parent(node), self.uid)? != self.dirs[0]
                {
                    return Err(Error::Stale);
                }
                // Only an empty ENODATA from the admitted descriptor can
                // start an independently witnessed fallback observation.
                if buf.is_empty()
                    && read
                        .as_ref()
                        .is_err_and(|e| e.raw_os_error() == Some(libc::ENODATA))
                {
                    return Err(Error::NotFound);
                }
            }
            if paired && read.is_err() {
                let id = self.check(node, &reader.get_ref().metadata().map_err(bad)?)?;
                if self.optional[node.optional().ok_or(Error::Protocol)?] != Some(id)
                    || self.identity(node) != Some(id)
                    || Self::directory(&self.parent(node), self.uid)? != self.dirs[0]
                {
                    return Err(Error::Stale);
                }
            }
            read.map_err(|e| optional_fault(node, paired, buf.is_empty(), e))?;
            if buf.len() > limit {
                return Err(Error::TooMany);
            }
            buf
        } else {
            return Err(Error::InvalidArgs);
        };
        #[cfg(not(feature = "service"))]
        if size != data.len() as u64 {
            return Err(Error::Protocol);
        }
        if node
            .optional()
            .is_some_and(|i| self.identity(node) != self.optional[i])
        {
            return Err(Error::Stale);
        }
        Ok(data)
    }
}

#[cfg(test)]
#[test]
fn ims2_session_is_an_independent_passive_endpoint() {
    let node = Node::Ims2Session;
    assert_eq!(node.name(), "ims2_session_v1");
    assert_eq!(node.optional(), Some(IMS2_SESSION));
    assert_ne!(node.optional(), Node::NrConfigTwo.optional());
    assert!(!node.writable());
    assert!(node.file().is_none() && node.source().is_none());
    assert!(node.settings_mode().is_none());
}

#[cfg(test)]
#[test]
fn nr_config_is_optional_read_only_and_uses_distinct_pins() {
    for (node, index, name) in [
        (Node::NrConfigOne, 10, "net_nr_config1_v1"),
        (Node::NrConfigTwo, 11, "net_nr_config2_v1"),
    ] {
        assert_eq!(node.name(), name);
        assert_eq!(node.optional(), Some(index));
        assert!(index > EQUIPMENT && index < OPTIONAL_COUNT);
        assert!(!node.writable());
        assert!(node.file().is_none() && node.source().is_none());
        assert!(node.settings_mode().is_none());
    }
}

#[cfg(test)]
#[test]
fn reports_have_no_general_endpoint_or_command_role() {
    let reports = Node::Reports;
    assert_eq!(reports.name(), "reports");
    assert!(!reports.writable());
    assert_eq!(reports.optional(), Some(REPORTS));
    assert!(reports.file().is_none() && reports.source().is_none());
    assert!(reports.settings_mode().is_none());
}

#[cfg(all(test, not(feature = "service")))]
#[path = "nodes/secondary_tests.rs"]
mod secondary_tests;

#[cfg(test)]
mod deferred_tests {
    use super::*;

    #[test]
    fn only_a_wholly_unavailable_paired_cut_can_defer_the_mode_observer() {
        for node in [
            Node::Dual,
            Node::ModeOne,
            Node::ModeTwo,
            Node::SecondaryNr,
            Node::Signal,
        ] {
            for paired in [false, true] {
                for empty in [false, true] {
                    for code in [
                        libc::EBUSY,
                        libc::EINTR,
                        libc::EIO,
                        libc::ENODEV,
                        libc::EBADF,
                        libc::ENODATA,
                        libc::EAGAIN,
                    ] {
                        let error = optional_fault(
                            node,
                            paired,
                            empty,
                            std::io::Error::from_raw_os_error(code),
                        );
                        let busy = node == Node::Dual && paired && empty && code == libc::EAGAIN;
                        assert_eq!(
                            error,
                            if busy {
                                Error::InProgress
                            } else {
                                Error::Aborted
                            }
                        );
                    }
                }
            }
        }
    }

    /// sim2_result_v1 answers EAGAIN while the kernel updates the record.
    /// Before, that ended the SIM2 start as Aborted and MM with exit 73.
    #[test]
    fn a_deferred_read_is_a_moment_and_a_failed_one_is_lost() {
        let error = |code| deferred(std::io::Error::from_raw_os_error(code));
        for code in [libc::EAGAIN, libc::EBUSY, libc::EINTR] {
            assert_eq!(error(code), Error::InProgress);
        }
        for code in [libc::EIO, libc::ENODEV, libc::EBADF] {
            assert_eq!(error(code), Error::Aborted);
        }
    }
}
