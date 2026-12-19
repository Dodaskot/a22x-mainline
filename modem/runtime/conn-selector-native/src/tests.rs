// SPDX-License-Identifier: GPL-2.0-or-later
//! Pure synthetic view. All path strings below index memory only. There is no
//! Linux adapter, filesystem, process, clock or real executable in this test.
use super::*;
use std::collections::BTreeMap;

fn note(name: &[u8], kind: u32, desc: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for word in [name.len() as u32, desc.len() as u32, kind] {
        bytes.extend(word.to_le_bytes());
    }
    for part in [name, desc] {
        bytes.extend_from_slice(part);
        bytes.resize(bytes.len().next_multiple_of(4), 0);
    }
    bytes
}

#[test]
fn kernel_notes_require_exactly_one_complete_build_id() {
    let id = [0x41; 20];
    let valid = note(b"GNU\0", 3, &id);
    assert_eq!(build_id(&valid), Ok(id));
    for n in 0..valid.len() {
        assert_eq!(build_id(&valid[..n]), Err(Denied));
    }
    let many = [
        note(b"OS\0", 17, &[7; 3]),
        note(b"GNU\0", 1, &[]),
        valid.clone(),
        note(b"another\0", 3, &[8; 21]),
    ]
    .concat();
    assert_eq!(build_id(&many), Ok(id));
    for bad in [
        note(b"GNU", 3, &id),
        note(b"GNU\0more\0", 3, &id),
        note(b"", 3, &id),
        note(b"GNU\0", 2, &id),
        note(b"GNU\0", 3, &[0; 19]),
        note(b"GNU\0", 3, &[0; 21]),
        [valid.clone(), valid.clone()].concat(),
        [valid.clone(), vec![1]].concat(),
        vec![0; 65537],
    ] {
        assert_eq!(build_id(&bad), Err(Denied));
    }
    for offset in [0, 4] {
        let mut bad = valid.clone();
        bad[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(build_id(&bad), Err(Denied));
    }
    let mut name = vec![b'a'; 127];
    name.push(0);
    let at_limit = [note(&name, 1, &vec![0; 65_360]), valid.clone()].concat();
    assert_eq!(at_limit.len(), 65536);
    assert_eq!(build_id(&at_limit), Ok(id));
    name.insert(0, b'a');
    assert_eq!(
        build_id(&[note(&name, 1, &[]), valid].concat()),
        Err(Denied)
    );
}

#[test]
fn fixed_entry_point_rejects_bad_invocations_before_any_observation() {
    use std::os::unix::ffi::OsStringExt;
    for (argv, uid) in [
        (vec![], 0),
        (vec![PROGRAM.into()], 0),
        (vec![PROGRAM.into(), "start".into(), "more".into()], 0),
        (vec!["./a22x-conn-select".into(), "start".into()], 0),
        (vec![format!("{PROGRAM}.py").into(), "start".into()], 0),
        (vec![PROGRAM.into(), "start".into()], 1),
        (vec![PROGRAM.into(), "post".into()], 1),
        (vec![PROGRAM.into(), "outside_view".into()], 0),
        (vec![PROGRAM.into(), "POST".into()], 0),
        (vec![PROGRAM.into(), OsString::from_vec(vec![0xff])], 0),
    ] {
        let (mut fake, _) = fixture(0);
        assert_eq!(run(&mut fake, &argv, uid), Err(Denied));
        assert!(fake.trace.is_empty());
    }
    for name in ["start", "post"] {
        let (mut fake, _) = fixture(31);
        // Testing facts are available only to the private check() here.
        // The public entry point cannot be made to use them.
        assert_eq!(
            run(&mut fake, &[PROGRAM.into(), name.into()], 0),
            Err(Denied)
        );
        assert!(!fake.trace.contains(&Op::Start));
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Op {
    Uname,
    Meta(String),
    Read(String, usize),
    Entries(String),
    Readonly(String),
    Start,
}

type Mutation = Box<dyn FnOnce(&mut Fake)>;

struct Fake {
    kernel: Kernel,
    metadata: BTreeMap<String, Metadata>,
    data: BTreeMap<String, Vec<u8>>,
    names: Vec<String>,
    readonly: bool,
    trace: Vec<Op>,
    fail: Option<usize>,
    change: Option<(usize, Mutation)>,
}

impl Fake {
    fn record(&mut self, op: Op) -> Result<()> {
        let at = self.trace.len();
        self.trace.push(op);
        if self.fail == Some(at) {
            return Err(Denied);
        }
        if self.change.as_ref().is_some_and(|(i, _)| *i == at) {
            let (_, change) = self.change.take().unwrap();
            change(self);
        }
        Ok(())
    }
    fn at(&mut self, event: usize, change: impl FnOnce(&mut Fake) + 'static) {
        self.change = Some((event, Box::new(change)));
    }
    fn info(&mut self, name: &str) -> &mut Metadata {
        self.metadata.get_mut(name).unwrap()
    }
    fn deny(&mut self, facts: &Facts, phase: Phase) {
        assert_eq!(check(self, phase, facts), Err(Denied));
        assert!(!self.trace.contains(&Op::Start));
    }
}
impl Io for Fake {
    fn uname(&mut self) -> Result<Kernel> {
        self.record(Op::Uname)?;
        Ok(Kernel {
            machine: self.kernel.machine.clone(),
            release: self.kernel.release.clone(),
            version: self.kernel.version.clone(),
        })
    }
    fn meta(&mut self, path: &str) -> Result<Option<Metadata>> {
        self.record(Op::Meta(path.into()))?;
        Ok(self.metadata.get(path).copied())
    }
    fn entries(&mut self, path: &str) -> Result<Vec<String>> {
        self.record(Op::Entries(path.into()))?;
        Ok(self.names.clone())
    }
    fn readonly(&mut self, path: &str) -> Result<bool> {
        self.record(Op::Readonly(path.into()))?;
        Ok(self.readonly)
    }
    fn read(&mut self, path: &str, limit: usize) -> Result<Vec<u8>> {
        self.record(Op::Read(path.into(), limit))?;
        let bytes = self.data.get(path).ok_or(Denied)?;
        require(!bytes.is_empty() && bytes.len() <= limit)?;
        Ok(bytes.clone())
    }
    fn start(&mut self) -> Result<()> {
        self.record(Op::Start)
    }
}

fn info(inode: u64, mode: u32, size: usize) -> Metadata {
    Metadata {
        device: 1,
        inode,
        mode,
        links: 1,
        uid: 0,
        gid: 0,
        size: size as u64,
        access_seconds: 0,
        modified_ns: 8,
        changed_ns: 9,
    }
}
fn source() -> String {
    format!("{MUX}/{RELEASE}")
}
fn visible(i: usize) -> String {
    format!("{BASE}/{}.ko", NAMES[i])
}
fn provided(i: usize) -> String {
    format!("{}/{}.ko", source(), NAMES[i])
}
fn node(i: usize) -> String {
    format!("/sys/module/{}", NAMES[i])
}
fn state(i: usize) -> String {
    format!("{}/initstate", node(i))
}
fn note_path(i: usize) -> String {
    format!("{}/notes/.note.gnu.build-id", node(i))
}
fn fact(bytes: &[u8]) -> FileFact {
    FileFact {
        size: bytes.len(),
        digest: sha256(bytes.to_vec()),
    }
}

fn fixture(mask: u8) -> (Fake, Facts) {
    let mut facts = CURRENT;
    let mut model = Fake {
        kernel: Kernel {
            machine: "aarch64".into(),
            release: RELEASE.into(),
            version: "#1 SMP PREEMPT any build".into(),
        },
        metadata: BTreeMap::new(),
        data: BTreeMap::new(),
        names: NAMES.map(|n| format!("{n}.ko")).to_vec(),
        readonly: true,
        trace: Vec::new(),
        fail: None,
        change: None,
    };
    model.names.sort_unstable();
    for (i, path) in ["/", "/run", "/run/a22x", BASE, MUX, &source()]
        .into_iter()
        .enumerate()
    {
        let bits = if i < 3 { 0o755 } else { 0o700 };
        model
            .metadata
            .insert(path.into(), info(i as u64, DIRECTORY | bits, 0));
    }
    let bytes = vec![1; 18];
    facts.tool = fact(&bytes);
    model
        .metadata
        .insert(WMT.into(), info(11, REGULAR | 0o755, bytes.len()));
    model.data.insert(WMT.into(), bytes);
    for (i, item) in facts.items.iter_mut().enumerate() {
        let bytes = vec![7 + i as u8; 23 + i];
        let value = info(20 + i as u64, REGULAR | 0o644, bytes.len());
        model.metadata.insert(visible(i), value);
        model.metadata.insert(provided(i), value);
        item.file = fact(&bytes);
        model.data.insert(visible(i), bytes);
        let id = note(b"GNU\0", 3, &[i as u8; 20]);
        item.note = sha256(id.clone());
        if mask & (1 << i) != 0 {
            model
                .metadata
                .insert(node(i), info(30 + i as u64, DIRECTORY | 0o755, 0));
            model.data.insert(state(i), b"live\n".to_vec());
            model.data.insert(note_path(i), id);
        }
    }
    (model, facts)
}

fn expected(phase: Phase, present: bool) -> Vec<Op> {
    let resolve = || [Op::Uname];
    let mut trace = resolve().to_vec();
    match phase {
        Phase::Start => {
            for dir in ["/", "/run", "/run/a22x", BASE] {
                trace.push(Op::Meta(dir.into()));
            }
            trace.extend([
                Op::Meta(WMT.into()),
                Op::Read(WMT.into(), 18),
                Op::Meta(WMT.into()),
            ]);
            trace.extend([
                Op::Meta(MUX.into()),
                Op::Meta(source()),
                Op::Entries(source()),
            ]);
            for i in 0..5 {
                trace.extend([
                    Op::Meta(visible(i)),
                    Op::Read(visible(i), 23 + i),
                    Op::Meta(visible(i)),
                    Op::Readonly(visible(i)),
                    Op::Meta(provided(i)),
                ]);
            }
        }
        Phase::Post => trace.extend(resolve()),
    }
    for _ in 0..2 {
        for i in 0..5 {
            trace.push(Op::Meta(node(i)));
            if present {
                trace.extend([
                    Op::Read(state(i), 24),
                    Op::Read(note_path(i), 36),
                    Op::Read(state(i), 24),
                    Op::Meta(node(i)),
                ]);
            }
        }
    }
    trace.extend(resolve());
    if matches!(phase, Phase::Start) {
        trace.push(Op::Start);
    }
    trace
}

#[test]
fn start_and_post_preserve_complete_observation_order() {
    for (phase, mask) in [(Phase::Start, 0), (Phase::Start, 31), (Phase::Post, 31)] {
        let (mut fake, facts) = fixture(mask);
        assert_eq!(check(&mut fake, phase, &facts), Ok(()));
        assert_eq!(fake.trace, expected(phase, mask != 0));
    }
}

#[test]
fn every_failed_observation_and_failed_start_is_terminal() {
    for (phase, mask) in [(Phase::Start, 0), (Phase::Start, 31), (Phase::Post, 31)] {
        let success = expected(phase, mask != 0);
        for n in 0..success.len() {
            let (mut fake, facts) = fixture(mask);
            fake.fail = Some(n);
            assert_eq!(check(&mut fake, phase, &facts), Err(Denied));
            assert_eq!(fake.trace, success[..=n]);
        }
    }
}

#[test]
fn post_requires_five_and_start_never_accepts_a_fragment() {
    for mask in 0..32 {
        if mask != 0 && mask != 31 {
            let (mut fake, facts) = fixture(mask);
            fake.deny(&facts, Phase::Start);
        }
        if mask != 31 {
            let (mut fake, facts) = fixture(mask);
            fake.deny(&facts, Phase::Post);
        }
    }
}

#[test]
fn every_identity_check_rejects_machine_and_release_drift() {
    for phase in [Phase::Start, Phase::Post] {
        let trace = expected(phase, true);
        for (index, _) in trace.iter().enumerate().filter(|(_, op)| **op == Op::Uname) {
            for mismatch in 0..2 {
                let (mut fake, facts) = fixture(31);
                fake.at(index, move |f| match mismatch {
                    0 => f.kernel.machine = "other".into(),
                    _ => f.kernel.release.push_str("-other"),
                });
                fake.deny(&facts, phase);
            }
        }
    }
}

#[test]
fn root_ownership_permissions_types_and_exact_source_names() {
    for path in ["/", "/run", "/run/a22x", BASE, MUX, &source()] {
        for mutation in 0..5 {
            let (mut fake, facts) = fixture(0);
            let dir = fake.info(path);
            match mutation {
                0 => dir.mode |= 0o020,
                1 => dir.mode |= 0o1000,
                2 => dir.uid = 1,
                3 => dir.gid = 1,
                _ => dir.mode = 0o120755,
            }
            fake.deny(&facts, Phase::Start);
        }
        if path != "/" {
            let (mut fake, facts) = fixture(0);
            fake.info(path).mode ^= 0o004;
            fake.deny(&facts, Phase::Start);
        }
    }
    for mutation in 0..3 {
        let (mut fake, facts) = fixture(0);
        match mutation {
            0 => fake.names.push("extra".into()),
            1 => {
                fake.names.remove(1);
            }
            _ => fake.names[2] = fake.names[1].clone(),
        }
        fake.deny(&facts, Phase::Start);
    }
}

#[test]
fn all_file_metadata_and_hashes_are_required_before_the_start() {
    for path in [WMT.to_owned(), visible(0), provided(0)] {
        for mutation in 0..7 {
            let (mut fake, facts) = fixture(0);
            let file = fake.info(&path);
            match mutation {
                0 => file.uid = 1,
                1 => file.gid = 1,
                2 => file.links += 1,
                3 => file.size += 1,
                4 => file.mode |= 0o4000,
                5 => file.mode ^= 0o100,
                _ => file.mode = (file.mode & 0o777) | 0o120000,
            }
            fake.deny(&facts, Phase::Start);
        }
    }
    for path in std::iter::once(WMT.to_owned()).chain((0..5).map(visible)) {
        for mutation in 0..3 {
            let (mut fake, facts) = fixture(0);
            let data = fake.data.get_mut(&path).unwrap();
            match mutation {
                0 => data[0] ^= 1,
                1 => {
                    data.pop();
                }
                _ => data.push(0),
            }
            fake.deny(&facts, Phase::Start);
        }
    }
}

#[test]
fn comparing_stable_files_ignores_only_access_time() {
    let trace = expected(Phase::Start, false);
    let at = trace
        .iter()
        .position(|op| *op == Op::Read(WMT.into(), 18))
        .unwrap()
        + 1;
    for mutation in 0..10 {
        let (mut fake, facts) = fixture(0);
        fake.at(at, move |f| {
            let m = f.info(WMT);
            match mutation {
                0 => m.device += 1,
                1 => m.inode += 1,
                2 => m.mode ^= 0o001,
                3 => m.links += 1,
                4 => m.uid += 1,
                5 => m.gid += 1,
                6 => m.size += 1,
                7 => m.modified_ns += 1,
                8 => m.changed_ns += 1,
                _ => m.access_seconds += 1,
            }
        });
        if mutation == 9 {
            assert_eq!(check(&mut fake, Phase::Start, &facts), Ok(()));
        } else {
            fake.deny(&facts, Phase::Start);
        }
    }
}

#[test]
fn mounted_view_must_be_readonly_with_five_distinct_matching_identities() {
    let (mut fake, facts) = fixture(0);
    fake.readonly = false;
    fake.deny(&facts, Phase::Start);
    for i in 0..5 {
        for mutation in 0..2 {
            let (mut fake, facts) = fixture(0);
            let m = fake.info(&provided(i));
            if mutation == 0 {
                m.device += 1;
            } else {
                m.inode += 1;
            }
            fake.deny(&facts, Phase::Start);
        }
    }
    let (mut fake, facts) = fixture(0);
    for path in [visible(0), provided(0)] {
        fake.info(&path).inode = 21;
    }
    fake.deny(&facts, Phase::Start);
}

#[test]
fn live_state_requires_both_reads_note_digest_and_stable_node() {
    for phase in [Phase::Start, Phase::Post] {
        let trace = expected(phase, true);
        let at = trace
            .iter()
            .position(|op| *op == Op::Read(note_path(0), 36))
            .unwrap();
        for mutation in 0..8 {
            let (mut fake, facts) = fixture(31);
            fake.at(at, move |f| match mutation {
                0 => {
                    f.data.insert(state(0), b"gone\n".to_vec());
                }
                1 => {
                    f.metadata.remove(&node(0));
                }
                2 => f.info(&node(0)).inode += 1,
                3 => f.data.get_mut(&note_path(0)).unwrap()[19] ^= 1,
                4 => {
                    f.data.get_mut(&note_path(0)).unwrap().pop();
                }
                5 => f.data.get_mut(&note_path(0)).unwrap().push(0),
                6 => f.info(&node(0)).changed_ns += 1,
                _ => f.info(&node(0)).access_seconds += 1,
            });
            fake.deny(&facts, phase);
        }
        let (mut fake, facts) = fixture(31);
        fake.info(&node(3)).mode = REGULAR | 0o644;
        fake.deny(&facts, phase);
        let (mut fake, facts) = fixture(31);
        fake.data.insert(state(4), b"live".to_vec());
        fake.deny(&facts, phase);
    }
}

#[test]
fn swapping_nodes_between_complete_snapshots_is_rejected() {
    for phase in [Phase::Start, Phase::Post] {
        let trace = expected(phase, true);
        let pos = trace
            .iter()
            .enumerate()
            .filter(|(_, op)| **op == Op::Meta(node(0)))
            .nth(2)
            .unwrap()
            .0;
        for change in 0..3 {
            let (mut fake, facts) = fixture(31);
            fake.at(pos, move |f| match change {
                0 => f.info(&node(3)).inode += 1,
                1 => f.info(&node(4)).device += 1,
                _ => {
                    for i in 0..5 {
                        f.metadata.remove(&node(i));
                    }
                }
            });
            fake.deny(&facts, phase);
        }
    }
    let trace = expected(Phase::Start, false);
    let pos = trace
        .iter()
        .enumerate()
        .filter(|(_, op)| **op == Op::Meta(node(0)))
        .nth(1)
        .unwrap()
        .0;
    let (mut fake, facts) = fixture(0);
    fake.at(pos, |f| {
        let (other, _) = fixture(31);
        f.metadata = other.metadata;
        f.data = other.data;
    });
    fake.deny(&facts, Phase::Start);
}
