//! Inject failures at each durability boundary. No file names or OS I/O.
use super::*;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone)]
struct Trace {
    slot: Slot,
    steps: Rc<RefCell<Vec<&'static str>>>,
    failure: &'static str,
}

impl Trace {
    fn new(slot: Slot, failure: &'static str) -> Self {
        Self {
            slot,
            steps: Rc::default(),
            failure,
        }
    }
    fn step(&self, name: &'static str) -> io::Result<()> {
        self.steps.borrow_mut().push(name);
        match self.failure {
            s if s == name => Err(io::ErrorKind::Other.into()),
            "missing" if name == "clear" => Err(io::ErrorKind::NotFound.into()),
            _ => Ok(()),
        }
    }
}

struct Pending(Trace);
impl Write for Pending {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        assert_eq!(data, b"ttl 2\n");
        self.0.step("write")?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.step("flush")
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.0.step("close").unwrap();
    }
}

impl AtomicStore for Trace {
    type Record = Pending;
    type Name = Slot;
    fn create(&self, slot: Slot) -> io::Result<(Slot, Pending)> {
        assert_eq!(slot, self.slot);
        self.step("create")?;
        Ok((slot, Pending(self.clone())))
    }
    fn sync(file: &Pending) -> io::Result<()> {
        file.0.step("sync")
    }
    fn publish(&self, slot: Slot, name: &Slot) -> io::Result<()> {
        assert_eq!((*name, slot), (self.slot, self.slot));
        self.step("publish")
    }
    fn discard(&self, name: Slot) {
        assert_eq!(name, self.slot);
        self.step("discard").unwrap();
    }
    fn clear(&self, slot: Slot) -> io::Result<()> {
        assert_eq!(slot, self.slot);
        self.step("clear")
    }
    fn sync_directory(&self) -> io::Result<()> {
        self.step("directory")
    }
}

#[test]
fn one_atomic_publication_before_directory_sync_even_if_the_latter_fails() {
    for slot in Slot::ALL {
        let steps = [
            "create",
            "write",
            "flush",
            "sync",
            "close",
            "publish",
            "directory",
        ];
        for failure in [
            "",
            "create",
            "write",
            "flush",
            "sync",
            "publish",
            "directory",
        ] {
            let io = Trace::new(slot, failure);
            let record = Bound::Until(2 * SECOND + 1).encode(SECOND);
            let result = persist(&io, slot, record.as_deref());
            assert_eq!(result.is_ok(), failure.is_empty());
            let mut expected = steps.to_vec();
            if let Some(at) = steps.iter().position(|v| *v == failure) {
                expected.truncate(at + 1);
                if (1..=3).contains(&at) {
                    expected.push("close");
                }
                if (1..=5).contains(&at) {
                    expected.push("discard");
                }
            }
            assert_eq!(*io.steps.borrow(), expected);
        }
    }
}

#[test]
fn clearing_absent_marker_has_no_directory_sync() {
    for slot in Slot::ALL {
        for failure in ["", "missing", "clear", "directory"] {
            let io = Trace::new(slot, failure);
            let result = persist(&io, slot, Bound::Clear.encode(1).as_deref());
            assert_eq!(result.is_ok(), matches!(failure, "" | "missing"));
            let expected: &[&str] = if matches!(failure, "clear" | "missing") {
                &["clear"]
            } else {
                &["clear", "directory"]
            };
            assert_eq!(io.steps.borrow().as_slice(), expected);
        }
    }
}
