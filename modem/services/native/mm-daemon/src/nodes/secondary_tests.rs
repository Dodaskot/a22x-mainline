//! Private synthetic directory only. Never write a query or start a transport.
use super::{Error, Node, Nodes};
use std::fs::{self, DirBuilder, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const QUERY: &str = "sim2_settings_v1";
const RESULT: &str = "sim2_result_v1";

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "a22x-secondary-nodes-{}-{stamp}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let fixture = Self(root.join("n084"));
        for dir in [&root, &fixture.0] {
            DirBuilder::new().mode(0o700).create(dir).unwrap();
        }
        fixture.create("net_mode1_v1", 0o400, b"unchanged\n");
        fixture
    }

    fn create(&self, name: &str, mode: u32, data: &[u8]) {
        let file = OpenOptions::new()
            .mode(mode)
            .write(true)
            .create_new(true)
            .open(self.0.join(name))
            .unwrap();
        if !data.is_empty() {
            assert_ne!(name, QUERY);
            (&file).write_all(data).unwrap();
        }
        file.set_permissions(Permissions::from_mode(mode)).unwrap();
    }

    fn admit(&self) -> Nodes {
        let nodes =
            Nodes::fixture(self.0.parent().unwrap(), self.0.metadata().unwrap().uid()).unwrap();
        assert_eq!(nodes.read(Node::ModeOne).unwrap(), b"unchanged\n");
        nodes
    }

    fn pair(&self, data: &[u8]) -> Nodes {
        self.create(QUERY, 0o200, &[]);
        self.create(RESULT, 0o400, data);
        self.admit()
    }

    fn unavailable(&self, nodes: &Nodes) {
        assert!(nodes.open(Node::SecondaryQuery).is_err());
        assert!(nodes.read(Node::SecondaryResult).is_err());
        assert_eq!(nodes.read(Node::ModeOne).unwrap(), b"unchanged\n");
    }
}

#[test]
fn admission_needs_both_original_names_and_never_promotes_a_late_peer() {
    for first in [QUERY, RESULT] {
        let f = Fixture::new();
        let absent = f.admit();
        f.unavailable(&absent);
        let second = if first == QUERY { RESULT } else { QUERY };
        let add = |name| f.create(name, if name == QUERY { 0o200 } else { 0o400 }, &[]);
        add(first);
        let partial = f.admit();
        f.unavailable(&partial);
        add(second);
        f.unavailable(&absent);
        f.unavailable(&partial);
        let complete = f.admit();
        let query = complete.open(Node::SecondaryQuery).unwrap();
        assert_eq!(query.metadata().unwrap().len(), 0);
        assert!(complete.read(Node::SecondaryResult).unwrap().is_empty());
        assert_eq!(complete.read(Node::SecondaryQuery), Err(Error::Unsupported));
    }
}

#[test]
fn result_limit_accepts_an_exact_fit_and_never_returns_a_truncated_prefix() {
    for size in [1, 511, 512, 513, 1024] {
        let f = Fixture::new();
        let expected = vec![b'x'; size];
        let nodes = f.pair(&expected);
        let result = nodes.read(Node::SecondaryResult);
        if size <= 512 {
            assert_eq!(result.unwrap(), expected);
        } else {
            assert_eq!(result, Err(Error::TooMany));
        }
        assert_eq!(f.0.join(QUERY).metadata().unwrap().len(), 0);
    }
}

#[test]
fn unsuitable_mode_on_either_member_disables_the_pair_only() {
    for (name, mode) in [
        (QUERY, 0o600),
        (QUERY, 0o400),
        (RESULT, 0o600),
        (RESULT, 0o200),
    ] {
        let f = Fixture::new();
        let initial = f.pair(b"result\n");
        fs::set_permissions(f.0.join(name), Permissions::from_mode(mode)).unwrap();
        f.unavailable(&initial);
        f.unavailable(&f.admit());
    }
}

#[test]
fn changing_either_identity_invalidates_both_handles_even_with_the_original_modes() {
    for name in [QUERY, RESULT] {
        let f = Fixture::new();
        let old = f.pair(b"first\n");
        assert_eq!(old.read(Node::SecondaryResult).unwrap(), b"first\n");
        fs::rename(f.0.join(name), f.0.join("prior")).unwrap();
        f.unavailable(&old);
        if name == QUERY {
            f.create(QUERY, 0o200, &[])
        } else {
            f.create(RESULT, 0o400, b"new\n")
        }
        f.unavailable(&old);
        let replacement = f.admit();
        assert!(replacement.open(Node::SecondaryQuery).is_ok());
        assert!(replacement.read(Node::SecondaryResult).is_ok());
    }
}

#[test]
fn symlink_or_second_link_on_either_member_never_reaches_a_descriptor() {
    for name in [QUERY, RESULT] {
        let f = Fixture::new();
        let old = f.pair(b"fixture\n");
        let target = f.0.join(name);
        let prior = f.0.join("prior");
        fs::rename(&target, &prior).unwrap();
        symlink(&prior, &target).unwrap();
        f.unavailable(&old);
        f.unavailable(&f.admit());

        let f = Fixture::new();
        let old = f.pair(b"fixture\n");
        fs::hard_link(f.0.join(name), f.0.join("second")).unwrap();
        f.unavailable(&old);
        f.unavailable(&f.admit());
    }
}
