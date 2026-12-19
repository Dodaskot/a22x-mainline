// SPDX-License-Identifier: MIT
use super::*;

#[test]
fn explicit_policy_is_local_to_one_owner_and_one_unbroken_revision() {
    let f = Fixture::new();
    let mut files = f.files();
    assert!(matches!(files.explicit_policy(), Ok(None)));
    let path = f.path("policy/apn");
    let row = b"ipv4v6 Data.test\n";
    write(&path, 0o600, row);
    let first = files.explicit_policy().unwrap().unwrap();
    let (kind, name, revision) = first.fields();
    assert!(kind == 6 && name == "Data.test");
    assert!(files.inputs().unwrap().0.initial.confirms(Some(revision)));
    let mut other = f.files();
    assert!(!other.inputs().unwrap().0.initial.confirms(Some(revision)));

    // Same visible text, different inode. Even restoring the old inode
    // after that observed change must not revive the original decision.
    let old = f.path("policy/previous");
    fs::rename(&path, &old).unwrap();
    write(&path, 0o600, row);
    let second = files.explicit_policy().unwrap().unwrap();
    assert!(revision.upgrade().is_none());
    assert!(second.fields().1 == name);
    fs::rename(&old, &path).unwrap();
    let inputs = files.inputs().unwrap().0;
    assert!(!inputs.initial.confirms(Some(revision)));
    assert!(!inputs.initial.confirms(Some(second.fields().2)));

    let current = files.explicit_policy().unwrap().unwrap();
    write(&f.path("run/a22x-data-off"), 0o600, &[]);
    let (inputs, enabled) = files.inputs().unwrap();
    assert!(!enabled && !inputs.initial.confirms(Some(current.fields().2)));
}
