//! Exercise the public callback with typed spool records. The test owner
//! models the agreed Inbox interface and uses the real store, decoder,
//! backend and archive, without a daemon, subscriber, device or bus.
use a22x_inbox_core::Clock;
use a22x_inbox_io::{Folder, Receipt, Spool};
use a22x_mms_service::*;
use a22x_telephony::{
    backend::{Backend, Id},
    sms_store::file_name,
    subscription::{Line, LineState},
};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write as _;
use std::num::NonZeroU32;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const NEXT: Binding = Binding {
    slot: Slot::One,
    generation: 2,
};
const TEST_DB: &[u8] = br#"<apns><apn mcc="001" mnc="01" apn="mms.test" type="mms" mmsc="https://carrier.example/submit"/></apns>"#;
const PUSH: &[u8] = &[1, 6, 1, 190, 140, 130, 0];
const END: u64 = 10_000_000_000;

struct Private(PathBuf);
impl Private {
    fn new() -> Self {
        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let root = std::env::var_os("EVIDENCE")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let root = root.join(format!("mms-synthetic-{}-{id}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        let private = Self(root);
        for folder in ["inbox", "read"] {
            DirBuilder::new()
                .mode(0o700)
                .create(private.0.join(folder))
                .unwrap();
        }
        private
    }
    fn open(&self) -> Spool {
        Spool::from_file(File::open(&self.0).unwrap()).unwrap()
    }
    fn write(&self, slot: Option<Slot>, raw: &[u8]) {
        let mut hex = String::new();
        for b in raw {
            write!(hex, "{b:02x}").unwrap();
        }
        let name = file_name(slot, &hex).unwrap();
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.0.join("inbox").join(name))
            .unwrap();
        writeln!(f, "{hex}").unwrap();
    }
    fn files(&self, area: &str) -> usize {
        fs::read_dir(self.0.join(area)).unwrap().count()
    }
}
impl Drop for Private {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn frame(seed: u8, part: Option<(u8, u8, u8)>, payload: &[u8]) -> Vec<u8> {
    let mut header = vec![5, 4, 11, 132, 18, 52];
    if let Some((reference, total, index)) = part {
        header.extend([0, 3, reference, total, index]);
    }
    let mut raw = vec![2, seed, 0, 0, 0, 0, 0, 64, 2, 129, 0x21, 0, 4];
    raw.extend([0x62, 0x21, 0x51, 0x21, 0x43, 0x65, 0]);
    raw.extend([(1 + header.len() + payload.len()) as u8, header.len() as u8]);
    raw.extend(header);
    raw.extend(payload);
    raw[5] = (raw.len() - 6) as u8;
    raw
}

fn one(seed: u8) -> Vec<u8> {
    frame(seed, None, PUSH)
}
fn part(seed: u8, index: u8) -> Vec<u8> {
    frame(
        seed,
        Some((7, 2, index)),
        if index == 1 { &PUSH[..3] } else { &PUSH[3..] },
    )
}

fn registration() -> Registration<'static> {
    Registration {
        present: true,
        session: true,
        identity_received: true,
        ready: true,
        connected: true,
        modem_connected: true,
        unlock_required: 1,
        primary_slot: 1,
        single_slot: true,
        active: true,
        home: "00101",
        operator: "00101",
        packet_service_state: 2,
        registration_state: 1,
        primary_apn: Some("data.test"),
    }
}

fn request(existing: &[FileId]) -> Request<'_> {
    Request {
        registration: registration(),
        providers: Database::Missing,
        apns: Database::Bytes(TEST_DB),
        existing,
    }
}

fn confirm(intent: Intent, deadline: u64) -> Event<'static> {
    Event::Confirm {
        registration: registration(),
        link: Box::new(Context {
            request: intent,
            slot: Slot::One,
            cid: 4,
            interface: "mms0".into(),
            role: "mms".into(),
            confirmed: true,
            isolated_routes: true,
            apn: "MMS.TEST".into(),
            expires_at_ns: deadline,
            v4: Some(Family {
                address: "192.0.2.2".into(),
                prefix: 24,
                ..Family::default()
            }),
            v6: None,
        }),
        internet: "data0",
        ims: "ims0",
        path_in_use: false,
    }
}

fn exported(token: ExportToken, success: bool) -> Event<'static> {
    Event::Exported {
        registration: registration(),
        token,
        success,
    }
}

fn stage(service: &mut Service, intent: Intent, now: u64) -> ExportToken {
    let actions = service
        .observe(intent.binding(), now, confirm(intent, now + END))
        .unwrap();
    let [Action::Export { owner, token }] = actions.as_slice() else {
        panic!("missing export")
    };
    assert!(*owner == intent.binding());
    assert!(service.state().published().is_none());
    assert!(service.state().staged(*token).is_some());
    *token
}

fn activate(service: &mut Service, intent: Intent, now: u64) {
    let token = stage(service, intent, now);
    let actions = service
        .observe(intent.binding(), now, exported(token, true))
        .unwrap();
    assert!(
        matches!(actions.as_slice(), [Action::Advertise { owner }] if *owner == intent.binding())
    );
    assert!(service.state().published().is_some());
}

fn active() -> (Service, Intent) {
    let mut service = Service::default();
    let intent = service.prepare(ONE, 1, 0, request(&[])).unwrap();
    activate(&mut service, intent, 0);
    (service, intent)
}

fn backend() -> Backend {
    let mut backend = Backend::new(NonZeroU32::MIN);
    for owner in [ONE, TWO] {
        backend
            .update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
    }
    backend
}

#[derive(Default)]
struct Update {
    held: usize,
    ordinary: usize,
}

struct TestInbox {
    spool: Spool,
    held: BTreeMap<u64, Record>,
    published: BTreeMap<Id, Vec<u64>>,
    sequence: u64,
}

impl TestInbox {
    fn new(root: &Private) -> Self {
        Self {
            spool: root.open(),
            held: BTreeMap::new(),
            published: BTreeMap::new(),
            sequence: 0,
        }
    }

    fn poll_with(
        &mut self,
        backend: &mut Backend,
        _now: Clock,
        _serials: &mut impl FnMut() -> u64,
        route: &mut impl FnMut(Binding, &Record) -> Result<bool, Error>,
    ) -> Result<Update, Error> {
        let mut update = Update::default();
        for record in self.spool.scan(Folder::Inbox).map_err(|_| Error::Aborted)? {
            if record.entry().map_err(|_| Error::Protocol)?.is_none() {
                continue;
            }
            let owner = backend.line(Slot::One).owner;
            if record.slot() == Some(Slot::One) && route(owner, &record)? {
                self.held.insert(record.id, record);
                update.held += 1;
            } else {
                update.ordinary += 1;
            }
        }
        Ok(update)
    }

    fn held(&self, owner: Binding) -> Vec<&Record> {
        self.held
            .values()
            .filter(|r| {
                r.slot() == Some(owner.slot)
                    && !self.published.values().any(|files| files.contains(&r.id))
            })
            .collect()
    }

    fn publish_mms(
        &mut self,
        backend: &mut Backend,
        owner: Binding,
        files: &[u64],
        data: Vec<u8>,
    ) -> Result<Id, Error> {
        if files.is_empty() || !files.iter().all(|id| self.held.contains_key(id)) || data != PUSH {
            return Err(Error::Protocol);
        }
        let first = &self.held[&files[0]];
        let entry = first
            .entry()
            .map_err(|_| Error::Protocol)?
            .ok_or(Error::Protocol)?;
        assert!(!entry.message.timestamp.is_empty());
        self.sequence += 1;
        let id = backend.incoming(
            owner,
            self.sequence,
            entry.message.sender,
            Some(String::new()),
        )?;
        self.published.insert(id, files.to_vec());
        Ok(id)
    }

    fn withdraw_mms(&mut self, backend: &mut Backend, owner: Binding) {
        for id in self.published.keys() {
            backend.delete(owner, *id).unwrap();
        }
        self.published.clear();
    }

    fn complete(&mut self, backend: &mut Backend, owner: Binding, id: Id) -> Vec<u64> {
        let ids = &self.published[&id];
        let records = ids.iter().map(|file| &self.held[file]).collect::<Vec<_>>();
        let Receipt::Archived { ids: done, .. } = self.spool.archive(owner, 1, &records).unwrap()
        else {
            panic!("uncertain archive")
        };
        assert!(&done == ids);
        backend.delete(owner, id).unwrap();
        self.published.remove(&id);
        for file in &done {
            self.held.remove(file);
        }
        done
    }
}

fn poll(service: &mut Service, inbox: &mut TestInbox, backend: &mut Backend) -> Update {
    let clock = Clock {
        boottime_ns: 1,
        realtime_ns: 1,
    };
    inbox
        .poll_with(backend, clock, &mut || 1, &mut |owner, record| {
            service.accept(owner, record)
        })
        .unwrap()
}

fn publication(actions: Vec<Action>) -> (Vec<FileId>, Vec<u8>) {
    let mut iter = actions.into_iter();
    let Some(Action::Publish {
        owner: ONE,
        files,
        data,
    }) = iter.next()
    else {
        panic!("missing offer")
    };
    assert!(iter.next().is_none());
    (files, data)
}

#[test]
fn no_service_no_redirect_and_preexisting_files_are_excluded() {
    let root = Private::new();
    let mut spool = root.open();
    root.write(Some(Slot::One), &one(1));
    root.write(Some(Slot::Two), &one(2));
    root.write(None, &one(3));
    let mut ordinary = one(4);
    ordinary[25] ^= 1;
    root.write(Some(Slot::One), &ordinary);
    let records = spool.scan(Folder::Inbox).unwrap();
    let mut service = Service::default();
    for record in &records {
        assert!(!service.accept(ONE, record).unwrap());
    }
    let old = records.iter().find(|r| r.raw[1] == 1).unwrap();
    let intent = service.prepare(ONE, 1, 0, request(&[old.id])).unwrap();
    activate(&mut service, intent, 0);
    for record in &records {
        assert_eq!(service.accept(ONE, record).unwrap(), record.id == old.id);
        assert!(!service.accept(TWO, record).unwrap());
    }
    assert!(service
        .finish(ONE, 1, registration(), &[old])
        .unwrap()
        .is_empty());
    assert!(service
        .finish(TWO, 1, registration(), &[])
        .unwrap()
        .is_empty());
    assert_eq!(root.files("inbox"), 4);
}

#[test]
fn split_arrivals_publish_once_then_archive_exact_sources() {
    let root = Private::new();
    let mut inbox = TestInbox::new(&root);
    let mut backend = backend();
    let mut service = Service::default();
    let intent = service.prepare(ONE, 1, 0, request(&[])).unwrap();
    root.write(Some(Slot::One), &part(1, 2));
    root.write(Some(Slot::Two), &part(2, 1));
    let update = poll(&mut service, &mut inbox, &mut backend);
    assert_eq!((update.held, update.ordinary), (1, 1));
    assert!(service
        .finish(ONE, 1, registration(), &inbox.held(ONE))
        .unwrap()
        .is_empty());
    let token = stage(&mut service, intent, 1);
    assert!(service
        .finish(ONE, 2, registration(), &inbox.held(ONE))
        .unwrap()
        .is_empty());
    service.observe(ONE, 3, exported(token, true)).unwrap();
    assert!(service
        .finish(ONE, 4, registration(), &inbox.held(ONE))
        .unwrap()
        .is_empty());
    root.write(Some(Slot::One), &part(3, 1));
    root.write(Some(Slot::One), &part(4, 1));
    let update = poll(&mut service, &mut inbox, &mut backend);
    assert_eq!(update.held, 2);
    let (files, data) = publication(
        service
            .finish(ONE, 5, registration(), &inbox.held(ONE))
            .unwrap(),
    );
    assert!(files.len() == 3 && data == PUSH);
    assert!(inbox.held[&files[0]].raw[1] != 1 && inbox.held[&files[2]].raw[1] == 1);
    assert!(service
        .finish(ONE, 6, registration(), &inbox.held(ONE))
        .unwrap()
        .is_empty());
    assert_eq!(service.published(ONE, &files[..2]), Err(Error::Stale));
    assert_eq!(service.published(TWO, &files), Err(Error::Stale));
    let mut swapped = files.clone();
    swapped.swap(0, 1);
    assert_eq!(service.published(ONE, &swapped), Err(Error::Stale));
    let id = inbox.publish_mms(&mut backend, ONE, &files, data).unwrap();
    service.published(ONE, &files).unwrap();
    assert!(inbox.held(ONE).is_empty());
    assert_eq!(service.published(ONE, &files), Err(Error::Stale));
    assert!(service
        .finish(ONE, 7, registration(), &[])
        .unwrap()
        .is_empty());
    assert!(backend.object(id).unwrap().text.as_deref() == Some(""));
    let archived = inbox.complete(&mut backend, ONE, id);
    service.forget(&archived);
    assert!(service
        .finish(ONE, 8, registration(), &[])
        .unwrap()
        .is_empty());
    assert_eq!((root.files("inbox"), root.files("read")), (1, 3));
    for record in inbox.spool.scan(Folder::Read).unwrap() {
        assert!(!service.accept(ONE, &record).unwrap());
    }
}

#[test]
fn withdrawal_preserves_sources_and_reoffers_only_confirmed_publications() {
    let root = Private::new();
    let mut inbox = TestInbox::new(&root);
    let mut backend = backend();
    let (mut service, intent) = active();
    root.write(Some(Slot::One), &one(1));
    root.write(Some(Slot::One), &one(2));
    poll(&mut service, &mut inbox, &mut backend);
    let mut actions = service
        .finish(ONE, 1, registration(), &inbox.held(ONE))
        .unwrap()
        .into_iter();
    let (confirmed, data) = publication(vec![actions.next().unwrap()]);
    let (unknown, _) = publication(vec![actions.next().unwrap()]);
    assert!(actions.next().is_none());
    inbox
        .publish_mms(&mut backend, ONE, &confirmed, data)
        .unwrap();
    service.published(ONE, &confirmed).unwrap();
    assert!(service
        .finish(ONE, 2, registration(), &inbox.held(ONE))
        .unwrap()
        .is_empty());
    assert!(matches!(
        service.check(ONE, END, registration()).as_slice(),
        [Action::Withdraw { owner: ONE }]
    ));
    inbox.withdraw_mms(&mut backend, ONE);
    assert_eq!(root.files("inbox"), 2);
    activate(&mut service, intent, END);
    let (files, data) = publication(
        service
            .finish(ONE, END + 1, registration(), &inbox.held(ONE))
            .unwrap(),
    );
    assert!(files == confirmed && data == PUSH);
    assert_eq!(service.published(ONE, &unknown), Err(Error::Aborted));
    assert!(service
        .finish(ONE, END + 2, registration(), &inbox.held(ONE))
        .unwrap()
        .is_empty());
    assert_eq!(root.files("read"), 0);
}

#[test]
fn changed_or_partial_views_abort_the_whole_scan() {
    for case in 0..5 {
        let root = Private::new();
        let mut spool = root.open();
        root.write(Some(Slot::One), &one(1));
        root.write(Some(Slot::One), &one(2));
        let mut records = spool.scan(Folder::Inbox).unwrap();
        let (mut service, _) = active();
        for r in &records {
            assert!(service.accept(ONE, r).unwrap());
        }
        match case {
            0 => records[1].stamp.ino += 1,
            1 => records[1].raw[3] ^= 1,
            2 => records[1].folder = Folder::Read,
            _ => {}
        }
        let view = match case {
            3 => vec![&records[0]],
            4 => vec![&records[0], &records[0]],
            _ => records.iter().collect(),
        };
        assert!(service.finish(ONE, 2, registration(), &view).is_err());
        assert!(matches!(
            service.finish(ONE, 3, registration(), &view),
            Err(Error::Aborted)
        ));
        assert!(matches!(
            service.interrupt(ONE).as_slice(),
            [Action::Withdraw { owner: ONE }]
        ));
        assert!(service.interrupt(ONE).is_empty());
        assert_eq!((root.files("inbox"), root.files("read")), (2, 0));
    }
}

#[test]
fn aliased_file_id_invalidates_scan_without_a_partial_publish() {
    let root = Private::new();
    let mut spool = root.open();
    root.write(Some(Slot::One), &one(1));
    let mut record = spool.scan(Folder::Inbox).unwrap().remove(0);
    let (mut service, _) = active();
    assert!(service.accept(ONE, &record).unwrap());
    assert!(service.accept(ONE, &record).unwrap());
    record.raw[3] ^= 1;
    assert_eq!(service.accept(ONE, &record), Err(Error::Stale));
    assert!(matches!(
        service.finish(ONE, 1, registration(), &[&record]),
        Err(Error::Aborted)
    ));
    assert!(matches!(
        service.check(ONE, 2, registration()).as_slice(),
        [Action::Withdraw { owner: ONE }]
    ));
    assert!(service.state().intent().is_none());
}

#[test]
fn slot_change_retires_original_owner_and_late_callbacks_are_inert() {
    let root = Private::new();
    let mut spool = root.open();
    root.write(Some(Slot::One), &part(1, 1));
    let old = spool.scan(Folder::Inbox).unwrap().remove(0);
    let (mut service, intent) = active();
    service.accept(ONE, &old).unwrap();
    assert!(service.interrupt(TWO).is_empty());
    assert!(matches!(
        service.check(NEXT, 3, registration()).as_slice(),
        [Action::Withdraw { owner: ONE }]
    ));
    assert_eq!(
        service.prepare(ONE, 99, 3, request(&[])).err(),
        Some(Unavailable::StaleRequest)
    );
    let current = service.prepare(NEXT, 2, 3, request(&[old.id])).unwrap();
    activate(&mut service, current, 3);
    root.write(Some(Slot::One), &part(2, 2));
    let fresh = spool.scan(Folder::Inbox).unwrap().remove(0);
    assert_eq!(service.accept(ONE, &old), Err(Error::Stale));
    assert!(service.accept(NEXT, &fresh).unwrap());
    assert!(service
        .finish(NEXT, 4, registration(), &[&old, &fresh])
        .unwrap()
        .is_empty());
    let failed = service.observe(ONE, 4, confirm(intent, END)).err().unwrap();
    assert_eq!(failed.reason, Unavailable::StaleRequest);
    assert!(failed.actions.is_empty());
    assert!(service.state().published().is_some());
    assert!(matches!(
        service.finish(ONE, 5, registration(), &[]),
        Err(Error::Stale)
    ));
    assert!(service.state().published().is_some());
}

#[test]
fn bearer_actions_carry_order_identity_and_rejection_withdrawal() {
    let (mut service, intent) = active();
    assert!(service.reserved(Method::Connect {
        apn_type: 0,
        apn: Some("MMS.TEST")
    }));
    assert_eq!(service.deadline_ns(), Some(END));
    let actions = service.observe(ONE, 1, confirm(intent, END + 1)).unwrap();
    assert!(matches!(
        actions.as_slice(),
        [Action::Refresh { owner: ONE }]
    ));
    let err = service.observe(ONE, 2, confirm(intent, END)).err().unwrap();
    assert_eq!(err.reason, Unavailable::StaleConfirmation);
    assert!(err.actions.is_empty());
    let actions = service
        .observe(ONE, END + 1, confirm(intent, END + 2))
        .unwrap();
    let [Action::Withdraw { owner: ONE }, Action::Export { owner: ONE, token }] =
        actions.as_slice()
    else {
        panic!()
    };
    assert!(service.state().published().is_none());
    service
        .observe(ONE, END + 1, exported(*token, true))
        .unwrap();
    let mut bad = confirm(intent, END + 4);
    if let Event::Confirm { link, .. } = &mut bad {
        link.isolated_routes = false;
    }
    let rejected = service.observe(ONE, END + 1, bad).err().unwrap();
    assert_eq!(rejected.reason, Unavailable::NotReady);
    assert!(matches!(
        rejected.actions.as_slice(),
        [Action::Withdraw { owner: ONE }]
    ));
    assert!(service.state().published().is_none());
    assert!(service.deadline_ns().is_none());
}

#[test]
fn pending_export_never_publishes_without_a_fresh_confirmation() {
    let mut service = Service::default();
    let intent = service.prepare(ONE, 1, 0, request(&[])).unwrap();
    let first = stage(&mut service, intent, 0);
    assert_eq!(
        service
            .observe(ONE, END, exported(first, true))
            .err()
            .unwrap()
            .reason,
        Unavailable::ExpiredContext
    );
    let second = stage(&mut service, intent, END);
    assert_eq!(
        service
            .observe(ONE, END, exported(first, true))
            .err()
            .unwrap()
            .reason,
        Unavailable::StaleRequest
    );
    assert!(service.state().staged(second).is_some());
    assert_eq!(
        service
            .observe(ONE, END, exported(second, false))
            .err()
            .unwrap()
            .reason,
        Unavailable::ExportFailed
    );
    assert!(service.state().published().is_none());
    assert!(service.state().intent().is_none());
}

#[test]
fn conflicting_fragments_stay_on_disk() {
    let root = Private::new();
    let mut spool = root.open();
    root.write(Some(Slot::One), &part(1, 1));
    root.write(Some(Slot::One), &part(2, 2));
    root.write(Some(Slot::One), &frame(3, Some((7, 2, 1)), &[2, 6, 1]));
    let records = spool.scan(Folder::Inbox).unwrap();
    let (mut service, _) = active();
    for record in &records {
        service.accept(ONE, record).unwrap();
    }
    assert!(service
        .finish(ONE, 1, registration(), &records.iter().collect::<Vec<_>>())
        .unwrap()
        .is_empty());
    assert_eq!(root.files("inbox"), 3);
}

#[test]
fn oversized_archive_never_creates_an_undeletable_publication() {
    let root = Private::new();
    let mut spool = root.open();
    for seed in 0..=u8::MAX {
        root.write(Some(Slot::One), &frame(seed, Some((5, 1, 1)), PUSH));
    }
    let records = spool.scan(Folder::Inbox).unwrap();
    let (mut service, _) = active();
    for record in &records {
        service.accept(ONE, record).unwrap();
    }
    assert!(matches!(
        service.finish(ONE, 1, registration(), &records.iter().collect::<Vec<_>>()),
        Err(Error::TooMany)
    ));
    assert!(matches!(
        service.interrupt(ONE).as_slice(),
        [Action::Withdraw { owner: ONE }]
    ));
    assert_eq!(root.files("inbox"), 256);
}

#[test]
fn raw_held_view_cannot_bypass_accept_or_revalidation_before_delivery() {
    let root = Private::new();
    let mut spool = root.open();
    root.write(Some(Slot::One), &one(1));
    let record = spool.scan(Folder::Inbox).unwrap().remove(0);
    let (mut service, _) = active();
    assert!(service
        .finish(ONE, 1, registration(), &[&record])
        .unwrap()
        .is_empty());
    assert!(service.accept(ONE, &record).unwrap());
    let mut disconnected = registration();
    disconnected.connected = false;
    assert!(matches!(
        service
            .finish(ONE, 2, disconnected, &[&record])
            .unwrap()
            .as_slice(),
        [Action::Withdraw { owner: ONE }]
    ));
    assert!(service.state().published().is_none());
    assert!(service.accept(ONE, &record).unwrap());
    assert_eq!(root.files("inbox"), 1);
    let intent = service.prepare(ONE, 2, 3, request(&[record.id])).unwrap();
    activate(&mut service, intent, 3);
    assert!(service.accept(ONE, &record).unwrap());
    assert!(service
        .finish(ONE, 4, registration(), &[&record])
        .unwrap()
        .is_empty());
    assert_eq!(root.files("read"), 0);
}

#[test]
fn stale_or_missing_view_cannot_make_a_second_local_publication() {
    let root = Private::new();
    let mut inbox = TestInbox::new(&root);
    let mut backend = backend();
    let (mut service, _) = active();
    root.write(Some(Slot::One), &one(1));
    assert_eq!(poll(&mut service, &mut inbox, &mut backend).held, 1);
    let (files, data) = publication(
        service
            .finish(ONE, 1, registration(), &inbox.held(ONE))
            .unwrap(),
    );
    backend
        .update_line(Line {
            owner: NEXT,
            state: LineState::Home,
        })
        .unwrap();
    assert!(matches!(
        inbox.publish_mms(&mut backend, ONE, &files, data),
        Err(Error::Stale)
    ));
    assert!(service
        .finish(ONE, 2, registration(), &inbox.held(ONE))
        .unwrap()
        .is_empty());
    assert!(matches!(
        service.interrupt(ONE).as_slice(),
        [Action::Withdraw { owner: ONE }]
    ));
    assert!(service.published(ONE, &files).is_err());
    let next = service.prepare(NEXT, 2, 3, request(&files)).unwrap();
    activate(&mut service, next, 3);
    assert!(service
        .finish(NEXT, 4, registration(), &inbox.held(NEXT))
        .unwrap()
        .is_empty());
    assert_eq!((root.files("inbox"), root.files("read")), (1, 0));
}

#[test]
fn archive_preflight_failure_does_not_forget_a_visible_source() {
    let root = Private::new();
    let mut inbox = TestInbox::new(&root);
    let mut backend = backend();
    let (mut service, _) = active();
    root.write(Some(Slot::One), &one(1));
    poll(&mut service, &mut inbox, &mut backend);
    let (files, data) = publication(
        service
            .finish(ONE, 1, registration(), &inbox.held(ONE))
            .unwrap(),
    );
    let id = inbox.publish_mms(&mut backend, ONE, &files, data).unwrap();
    service.published(ONE, &files).unwrap();
    let record = &inbox.held[&files[0]];
    let source = root.0.join("inbox").join(&record.name);
    let shadow = root.0.join("shadow");
    fs::hard_link(&source, &shadow).unwrap();
    assert!(inbox.spool.archive(ONE, 1, &[record]).is_err());
    assert!(backend.object(id).is_ok());
    assert!(service
        .finish(ONE, 2, registration(), &inbox.held(ONE))
        .unwrap()
        .is_empty());
    assert_eq!((root.files("inbox"), root.files("read")), (1, 0));
    assert!(source.exists());
}
