//! Incoming D18 SMS for a single MM owner. No service entry point, device,
//! bus or retry loop. Callers explicitly select the in-process writer and
//! exclude the shell writer before attaching. Only the caller can ack.
#![deny(unsafe_op_in_unsafe_fn)]
mod archive;
mod disk;
mod journal;
mod mailbox_seed;
mod mms;
mod snapshot;
mod watch;
mod writer;

use a22x_inbox_core::disposition::{self, Kind as Kind0, Replacements};
pub use a22x_inbox_core::ims_ready;
use a22x_inbox_core::report::{decode_report, Ledger, Verdict};
pub use a22x_inbox_core::report::{CountLog, PduCounts};
pub use a22x_inbox_core::sim_mail::Record as CardRecord;
pub use a22x_inbox_core::{Binding, Clock, Error, Slot, Voicemail};
use a22x_inbox_core::{Delivery, Entry, State, Update as Observed, MAX_FILES};
pub use a22x_inbox_io::Record;
use a22x_inbox_io::Spool;
pub use a22x_telephony::backend::{Backend, Id};
use a22x_telephony::sms_store::Layout;
use archive::Pending;
use disk::{Disk, Job, Reply};
use journal::Journal;
pub use mailbox_seed::MailboxSeed;
pub use snapshot::Published;
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::os::fd::BorrowedFd;
use std::sync::Arc;
use watch::Watch;
use writer::Batch;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Default)]
pub struct Update {
    pub added: Vec<Id>,
    pub removed: Vec<Id>,
    /// Matched delivery reports. The owner applies each to the backend.
    pub reported: Vec<Reported>,
    pub completion: Option<Completion>,
}

/// A status report matched an outgoing message of this exact binding.
/// `status` is the aggregate TP-ST to publish as DeliveryState.
pub struct Reported {
    pub owner: Binding,
    pub id: Id,
    pub status: u8,
    /// Recipient and TP-MR as the report names them.
    pub number: String,
    pub reference: u8,
}

pub struct Completion {
    pub owner: Binding,
    pub serial: u64,
    pub id: Id,
    /// Pass these to MMS forget only after a successful archive.
    pub files: Vec<u64>,
    pub result: Result<()>,
}

fn io_error(error: a22x_inbox_io::Error) -> Error {
    use a22x_inbox_io::Error as E;
    match error {
        E::InvalidArgs => Error::InvalidArgs,
        E::InvalidFrame | E::UnsafePath | E::Conflict => Error::Protocol,
        E::Missing => Error::NotFound,
        E::Busy | E::IngressPending | E::ArchivePending => Error::InProgress,
        E::Changed | E::Stale => Error::Stale,
        E::TooMany => Error::TooMany,
        E::Storage => Error::Aborted,
    }
}

enum Payload {
    Text(u64),
    Mms(Vec<u8>),
}
struct Message {
    owner: Binding,
    files: Vec<u64>,
    timestamp: String,
    payload: Payload,
    /// Octets of a data SMS. Not MMS: those are in `Payload::Mms`.
    binary: Option<Vec<u8>>,
}

#[derive(PartialEq, Eq)]
enum Kind {
    Sms,
    Indicator,
    Held,
    Published(Id),
    Duplicate,
}
struct Active {
    owner: Binding,
    record: Arc<Record>,
    kind: Kind,
}

// Local object publication order only. These numbers never authorize a
// ring read, identify a spool record, or retire a writer or journal entry.
#[derive(Default)]
struct Publications([u64; 2]);

impl Publications {
    fn next(&mut self, lines: &[Option<Binding>; 2], owner: Binding) -> Result<(&mut u64, u64)> {
        let lane = owner.slot as usize;
        if lines[lane] != Some(owner) || owner.generation == 0 {
            return Err(Error::Stale);
        }
        let counter = &mut self.0[lane];
        let next = counter.checked_add(1).ok_or(Error::TooMany)?;
        Ok((counter, next))
    }

    fn retire(&mut self, lines: &mut [Option<Binding>; 2], owner: Binding) -> Result<()> {
        let lane = owner.slot as usize;
        if lines[lane] != Some(owner) {
            return Err(Error::Stale);
        }
        lines[lane] = None;
        self.0[lane] = 0;
        Ok(())
    }
}

pub struct Inbox {
    watch: Watch,
    disk: Disk,
    publish_while_searching: bool,
    lines: [Option<Binding>; 2],
    voicemail: [Option<(Binding, Voicemail)>; 2],
    mailbox_read: [Option<Arc<()>>; 2],
    core: State,
    reports: Ledger,
    report_ids: BTreeMap<u64, Id>,
    reported: Vec<Reported>,
    counts: [PduCounts; 2],
    boottime_ns: u64,
    publications: Publications,
    last_serial: u64,
    fault: bool,
    writer: Option<Batch>,
    scanning: bool,
    changed: bool,
    pending: Option<Pending>,
    // History retains no PDU or card association. A name match or timestamp
    // alone is insufficient to promote an old file to a new generation.
    inventory: BTreeMap<String, u64>,
    arrivals: Vec<(Binding, Record)>,
    // At most one already routed native batch per full lane. Client
    // deletes and the independent line must remain operable under pressure.
    waiting: Vec<(Binding, Record)>,
    active: BTreeMap<u64, Active>,
    deferred: VecDeque<Delivery>,
    automatic: VecDeque<u64>,
    replacements: Replacements,
    replaced: VecDeque<u64>,
    messages: BTreeMap<Id, Message>,
    retired: Vec<Id>,
}

impl Inbox {
    /// D18 MM has confirmed the card and the empty transport boundary
    /// before attaching. Expose newly confirmed SMS on this unlocked line
    /// even while it searches. History and held MMS retain their own gates.
    pub fn attach_mm(backend: &mut Backend, root: File, journal: File, now: Clock) -> Result<Self> {
        let mut inbox = Self::attach(backend, root, journal, now)?;
        inbox.publish_while_searching = true;
        Ok(inbox)
    }

    /// Startup only. Supply distinct private 0700 directories, each already
    /// opened by the MM owner. If startup fails, discard the whole backend.
    pub fn attach(backend: &mut Backend, root: File, journal: File, now: Clock) -> Result<Self> {
        let path = journal::path(&root)?;
        if path == journal::path(&journal)? {
            return Err(Error::InvalidArgs);
        }
        let journal = Journal::new(journal)?;
        backend
            .attach_sms_store(&path, Layout::Inbox2, now.boottime_ns / 10_000_000)
            .map_err(writer::store_error)?;
        if journal::path(&root)? != path {
            return Err(Error::Stale);
        }
        let watch = Watch::new(&root)?;
        let mut spool = Spool::from_file(root).map_err(io_error)?;
        let history = spool.scan_owned_inbox().map_err(io_error)?;
        // An old archive cannot seed the dedup table of a newly bound SIM.
        // Only records archived in this incarnation have proven provenance.
        let mut inbox = Self {
            watch,
            disk: Disk::spawn(spool, journal)?,
            publish_while_searching: false,
            lines: [None, None],
            voicemail: [None, None],
            mailbox_read: [None, None],
            core: State::default(),
            reports: Ledger::default(),
            report_ids: BTreeMap::new(),
            reported: Vec::new(),
            counts: [PduCounts::default(); 2],
            boottime_ns: now.boottime_ns,
            publications: Publications::default(),
            last_serial: 0,
            fault: false,
            writer: None,
            scanning: false,
            changed: false,
            pending: None,
            inventory: BTreeMap::new(),
            arrivals: Vec::new(),
            waiting: Vec::new(),
            active: BTreeMap::new(),
            deferred: VecDeque::new(),
            automatic: VecDeque::new(),
            replacements: Replacements::default(),
            replaced: VecDeque::new(),
            messages: BTreeMap::new(),
            retired: Vec::new(),
        };
        inbox.history(history)?;
        inbox.refresh(backend, Some(now))?;
        backend.start_sms_writer().map_err(writer::store_error)?;
        Ok(inbox)
    }

    fn healthy(&self) -> Result<()> {
        if self.fault {
            Err(Error::Aborted)
        } else {
            Ok(())
        }
    }

    fn current(&self, owner: Binding) -> bool {
        self.lines[owner.slot as usize] == Some(owner)
    }

    /// Only a confirmed card snapshot or a live, durably admitted indication
    /// belongs to this card. Historical spool entries never seed it.
    pub fn voicemail(&self, owner: Binding) -> Option<Voicemail> {
        if self.fault || !self.current(owner) {
            return None;
        }
        let (source, value) = self.voicemail[owner.slot as usize]?;
        (source == owner).then_some(value)
    }

    fn refresh(&mut self, backend: &Backend, now: Option<Clock>) -> Result<()> {
        self.healthy()?;
        if let Some(clock) = now {
            if clock.boottime_ns < self.boottime_ns {
                return Err(Error::Stale);
            }
            self.boottime_ns = clock.boottime_ns;
        }
        for slot in Slot::ALL {
            let lane = slot as usize;
            let line = backend.line(slot);
            let live = (line.owner.generation != 0 && line.state.unlocked()).then_some(line.owner);
            if self.lines[lane] == live {
                continue;
            }
            if let Some(old) = self.lines[lane] {
                self.interrupt(old)?
            }
            if let Some(owner) = live {
                if self.core.bind(owner)?.owner.is_some() {
                    return Err(Error::Protocol);
                }
                self.reports.bind(owner)?;
                self.lines[lane] = Some(owner);
            }
        }
        Ok(())
    }

    /// Retire the local mapping before Backend::update_line removes the
    /// old generation's objects. Keep the spool and any submitted IO intact.
    pub fn interrupt(&mut self, owner: Binding) -> Result<()> {
        let lane = owner.slot as usize;
        if self.lines[lane].is_none() {
            return Ok(());
        }
        if !self.current(owner) {
            return Err(Error::Stale);
        }
        let retired = self.core.interrupt(owner)?;
        if retired.owner != Some(owner)
            || retired
                .files
                .iter()
                .any(|name| !self.inventory.contains_key(name))
        {
            return Err(Error::Protocol);
        }
        self.publications.retire(&mut self.lines, owner)?;
        self.reports.interrupt(owner);
        self.replacements.retire(owner);
        self.reported.retain(|r| r.owner != owner);
        self.voicemail[lane] = None;
        self.mailbox_read[lane] = None;
        self.arrivals.retain(|(b, _)| *b != owner);
        self.waiting.retain(|(b, _)| *b != owner);
        self.deferred.retain(|d| d.owner != owner);
        self.active.retain(|_, f| f.owner != owner);
        self.automatic.retain(|file| self.active.contains_key(file));
        self.messages.retain(|id, m| {
            if m.owner == owner {
                self.retired.push(*id);
                false
            } else {
                true
            }
        });
        Ok(())
    }

    fn index(&mut self, record: &Record) -> Result<()> {
        if self.inventory.contains_key(&record.name) {
            return Err(Error::Stale);
        }
        if self.inventory.len() >= 2 * MAX_FILES {
            return Err(Error::TooMany);
        }
        self.inventory.insert(record.name.clone(), record.id);
        Ok(())
    }

    fn history(&mut self, records: Vec<Record>) -> Result<()> {
        for record in records {
            self.index(&record)?
        }
        Ok(())
    }

    /// Opaque file IDs in the current spool, including excluded history.
    pub fn existing(&self) -> Vec<u64> {
        self.inventory.values().copied().collect()
    }
    pub fn watch_fd(&self) -> BorrowedFd<'_> {
        self.watch.fd()
    }
    /// Passive totals of admitted PDUs by type for one lane, since start.
    pub fn pdu_counts(&self, slot: Slot) -> PduCounts {
        self.counts[slot as usize]
    }

    /// Start matching delivery reports for a message the modem accepted.
    /// Call only after the Send reply was validated. Nothing is tracked
    /// unless a report was requested and every part has a confirmed
    /// reference; the reference comes from the modem's reply, never a guess.
    pub fn track_sms(
        &mut self,
        backend: &Backend,
        owner: Binding,
        id: Id,
        now_ns: u64,
    ) -> Result<()> {
        if !self.current(owner) {
            return Err(Error::Stale);
        }
        let object = backend.object(id)?;
        if object.owner != owner || !object.sms_options.delivery_report_request {
            return Ok(());
        }
        let parts = backend.sms_acceptances(owner, id)?;
        let Some(first) = parts.first() else {
            return Ok(());
        };
        if parts.len() != usize::from(first.total) {
            return Ok(());
        }
        let refs: Vec<Option<u8>> = parts.iter().map(|p| Some(p.reference)).collect();
        let validity = object.sms_options.validity().map(|m| m.saturating_mul(60));
        if self.report_ids.len() >= 1024 {
            let ledger = &self.reports;
            self.report_ids.retain(|raw, _| ledger.knows(*raw));
        }
        self.reports
            .submitted(owner, id.raw(), &object.number, &refs, now_ns, validity)?;
        self.report_ids.insert(id.raw(), id);
        Ok(())
    }

    /// A PDU of another type than DELIVER. Only a status report with a
    /// unique match on this lane changes anything; the rest is dropped.
    fn status_pdu(&mut self, owner: Binding, now: Clock, record: &Record) {
        let counts = &mut self.counts[owner.slot as usize];
        let Ok(Some(report)) = decode_report(&record.raw) else {
            return;
        };
        match self.reports.report(owner, now.boottime_ns, &report) {
            Verdict::Update { id, mm_state, .. } => {
                counts.matched = counts.matched.saturating_add(1);
                let status = u8::try_from(mm_state).ok();
                if let (Some(&id), Some(status)) = (self.report_ids.get(&id), status) {
                    self.reported.push(Reported {
                        owner,
                        id,
                        status,
                        number: report.recipient.clone(),
                        reference: report.reference,
                    });
                }
            }
            _ => counts.unmatched = counts.unmatched.saturating_add(1),
        }
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.core.deadline_ns()
    }
    /// Octets of a received data SMS, for the MM `Data` property.
    pub fn binary(&self, id: Id) -> Option<&[u8]> {
        self.messages.get(&id)?.binary.as_deref()
    }
    pub fn timestamp(&self, id: Id) -> Option<&str> {
        self.messages.get(&id).map(|m| m.timestamp.as_str())
    }
    pub fn owns(&self, id: Id) -> bool {
        self.messages.contains_key(&id)
    }
    pub fn busy(&self) -> bool {
        self.writer_pending()
            || self.scanning
            || self.pending.is_some()
            || !self.arrivals.is_empty()
            || !self.automatic.is_empty()
            || !self.replaced.is_empty()
    }

    /// Drive watch, archive and multipart deadlines without an MMS route.
    pub fn poll(
        &mut self,
        backend: &mut Backend,
        now: Clock,
        serials: &mut impl FnMut() -> u64,
    ) -> Result<Update> {
        self.poll_with(backend, now, serials, &mut |_, _| Ok(false))
    }

    /// Process one bounded disk reply. Route the entire admitted batch
    /// before publishing any SMS. Errors preserve sources and fence further
    /// publication when a partial callback outcome cannot be reconstructed.
    pub fn poll_with(
        &mut self,
        backend: &mut Backend,
        now: Clock,
        serials: &mut impl FnMut() -> u64,
        route: &mut impl FnMut(Binding, &Record) -> Result<bool>,
    ) -> Result<Update> {
        self.refresh(backend, Some(now))?;
        let mut update = Update {
            removed: std::mem::take(&mut self.retired),
            reported: std::mem::take(&mut self.reported),
            ..Update::default()
        };
        self.reports.expire(now.boottime_ns);
        if self.writer_pending() {
            return Ok(update);
        }
        if self.pending.is_some() {
            self.poll_archive(backend, &mut update)?;
            return Ok(update);
        }
        self.fault = true;
        self.changed |= self.watch.changed()?;
        if self.scanning {
            if let Some(reply) = self.disk.poll()? {
                let Reply::Scanned(records) = reply else {
                    return Err(Error::Protocol);
                };
                self.history(records)?;
                self.scanning = false;
            }
        }
        let fresh = !self.arrivals.is_empty();
        if fresh || !self.waiting.is_empty() {
            self.observe(now, route)?
        }
        self.deferred.extend(self.core.drain(now.boottime_ns));
        self.publish(backend, &mut update)?;
        if !self.scanning {
            if let Some(raw) = self.replaced.pop_front() {
                let old = self.messages.iter().find(|(id, _)| id.raw() == raw);
                if let Some((&old_id, message)) = old {
                    let (owner, files) = (message.owner, message.files.clone());
                    self.archive_with(owner, serials(), Some(old_id), files, true)?;
                }
            } else if let Some(id) = self.automatic.pop_front() {
                let owner = self.active.get(&id).ok_or(Error::Stale)?.owner;
                self.archive(owner, serials(), None, vec![id])?;
            } else if self.changed && !fresh && update.added.is_empty() {
                self.disk.send(Job::Scan)?;
                self.scanning = true;
                self.changed = false;
            }
        }
        self.fault = false;
        update.reported.append(&mut self.reported);
        Ok(update)
    }

    fn observe(
        &mut self,
        now: Clock,
        route: &mut impl FnMut(Binding, &Record) -> Result<bool>,
    ) -> Result<()> {
        let mut decoded = Vec::new();
        for (owner, record) in std::mem::take(&mut self.waiting) {
            let message = record
                .entry()
                .map_err(io_error)?
                .ok_or(Error::Protocol)?
                .message;
            decoded.push((owner, record, message, false, false));
        }
        for (owner, record) in std::mem::take(&mut self.arrivals) {
            if !self.current(owner) {
                continue;
            }
            self.counts[owner.slot as usize].note(&record.raw);
            // Writer admission already matched the complete IPC frame,
            // identity, lane and durable receipt. D18 skips only this
            // undecodable TPDU. Keep the original in the inventory without
            // another receipt, MMS callback, archive or MM object.
            let entry = match record.entry() {
                Ok(Some(entry)) => entry,
                // A status report is consumed here. It keeps its inventory
                // slot and never reaches the MM object table or an archive.
                Ok(None) | Err(a22x_inbox_io::Error::InvalidFrame) => {
                    self.status_pdu(owner, now, &record);
                    continue;
                }
                Err(error) => return Err(io_error(error)),
            };
            let held = owner.slot == Slot::One && route(owner, &record)?;
            let message = entry.message;
            decoded.push((owner, record, message, held, true));
        }
        for (owner, record, message, held, fresh) in decoded {
            // Type 0 is acknowledged by the writer and then shown to nobody.
            let silent = fresh && !held && disposition::classify(&message).kind == Kind0::Silent;
            let indication = message.indication.filter(|_| fresh && !held);
            if let Some(info) = indication {
                self.mailbox_read[owner.slot as usize] = None;
                self.voicemail[owner.slot as usize] = Some((owner, info.voicemail));
            }
            let kind = if held {
                Kind::Held
            } else if silent || indication.is_some_and(|i| !i.store) {
                // Discard at the UI boundary only. Archive the original
                // through the existing private, journalled spool operation.
                self.automatic.push_back(record.id);
                Kind::Indicator
            } else {
                let entry = Entry {
                    name: &record.name,
                    mtime_ns: record.mtime_ns,
                    message,
                };
                let outcome = match self.core.observe(owner, now, entry) {
                    Err(Error::TooMany) => {
                        // The producer and MMS port already consumed their
                        // one decision. Only the local SMS table is full.
                        self.waiting.push((owner, record));
                        continue;
                    }
                    other => other?,
                };
                match outcome {
                    Observed::Known => return Err(Error::Stale),
                    Observed::Duplicate => {
                        self.automatic.push_back(record.id);
                        Kind::Duplicate
                    }
                    Observed::Pending => Kind::Sms,
                    Observed::Received(delivery) => {
                        self.deferred.push_back(delivery);
                        Kind::Sms
                    }
                }
            };
            self.active.insert(
                record.id,
                Active {
                    owner,
                    record: Arc::new(record),
                    kind,
                },
            );
        }
        Ok(())
    }

    fn incoming(
        &mut self,
        backend: &mut Backend,
        owner: Binding,
        sender: String,
        text: String,
    ) -> Result<Id> {
        let (counter, sequence) = self.publications.next(&self.lines, owner)?;
        let id = backend.incoming(owner, sequence, sender, Some(text))?;
        *counter = sequence;
        Ok(id)
    }

    fn publish(&mut self, backend: &mut Backend, update: &mut Update) -> Result<()> {
        for _ in 0..self.deferred.len() {
            if backend.objects().count() >= a22x_telephony::backend::MAX_OBJECTS {
                break;
            }
            let mut delivery = self.deferred.pop_front().ok_or(Error::Protocol)?;
            let line = backend.line(delivery.owner.slot);
            if !self.current(delivery.owner) || line.owner != delivery.owner {
                return Err(Error::Stale);
            }
            if !self.publish_while_searching && !line.state.registered() {
                self.deferred.push_back(delivery);
                continue;
            }
            if delivery.files.is_empty()
                || self.core.files(delivery.owner, delivery.id)? != delivery.files
            {
                return Err(Error::Protocol);
            }
            let files = delivery
                .files
                .iter()
                .map(|name| {
                    let id = *self.inventory.get(name).ok_or(Error::Stale)?;
                    self.active
                        .get(&id)
                        .filter(|f| {
                            f.owner == delivery.owner
                                && f.kind == Kind::Sms
                                && f.record.id == id
                                && f.record.slot() == Some(delivery.owner.slot)
                                && f.record.name == *name
                        })
                        .map(|_| id)
                        .ok_or(Error::Stale)
                })
                .collect::<Result<Vec<_>>>()?;
            let (counter, sequence) = self.publications.next(&self.lines, delivery.owner)?;
            let class = delivery.class;
            let (replace, sender) = (delivery.replace, delivery.sender.clone());
            let id = match backend.publish_stored_sms(
                delivery.owner,
                sequence,
                &mut delivery.sender,
                &mut delivery.text,
            ) {
                // The MM object table can be full of unrelated objects. A
                // retained delivery has not initiated any new transport IO.
                Err(Error::TooMany) => {
                    self.deferred.push_front(delivery);
                    break;
                }
                other => other?,
            };
            *counter = sequence;
            if let Some(class) = class {
                // Cosmetic for clients: a failure never withdraws the SMS.
                let _ = backend.set_sms_class(delivery.owner, id, class);
            }
            if let Some(pid) = replace {
                let _ = backend.set_sms_replace(delivery.owner, id, pid);
            }
            // The new object exists and its record is durable. Only now is
            // the previous one with the same sender and PID queued for
            // removal; its files go to the archive, never deleted.
            if let Some(pid) = replace {
                if let Ok(Some(old)) =
                    self.replacements
                        .insert_key(delivery.owner, &sender, pid, id.raw())
                {
                    self.replaced.push_back(old);
                }
            }
            self.messages.insert(
                id,
                Message {
                    owner: delivery.owner,
                    files,
                    timestamp: delivery.timestamp,
                    payload: Payload::Text(delivery.id),
                    binary: delivery.binary,
                },
            );
            update.added.push(id);
        }
        Ok(())
    }
}

#[test]
fn publication_counters_commit_only_on_success_and_retire_one_generation() {
    let owners = Slot::ALL.map(|slot| Binding {
        slot,
        generation: 1,
    });
    for old in owners {
        let lane = old.slot as usize;
        let other = owners[1 - lane];
        let mut lines = owners.map(Some);
        let mut publications = Publications::default();
        for owner in [old, other, old] {
            let (counter, next) = publications.next(&lines, owner).unwrap();
            *counter = next;
        }
        // A full table does not consume an incoming number.
        assert_eq!(publications.next(&lines, old).unwrap().1, 3);
        assert_eq!(publications.next(&lines, old).unwrap().1, 3);
        publications.0[lane] = u64::MAX;
        assert!(matches!(
            publications.next(&lines, old),
            Err(Error::TooMany)
        ));
        publications.retire(&mut lines, old).unwrap();
        assert!(matches!(publications.next(&lines, old), Err(Error::Stale)));
        let new = Binding {
            generation: 2,
            ..old
        };
        lines[lane] = Some(new);
        let (counter, next) = publications.next(&lines, new).unwrap();
        assert_eq!(next, 1);
        *counter = next;
        assert_eq!(publications.retire(&mut lines, old), Err(Error::Stale));
        assert!(matches!(publications.next(&lines, old), Err(Error::Stale)));
        assert_eq!(publications.next(&lines, new).unwrap().1, 2);
        assert_eq!(publications.next(&lines, other).unwrap().1, 2);
    }
}
