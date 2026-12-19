use std::io::Read;

/// Read a complete ASCII record with room for one overflow byte. A short
/// read is not EOF. In particular, never spin retrying an interrupted
/// optional input on the thread responsible for the other MM services.
pub(crate) fn snapshot(
    mut reader: impl Read,
    limit: usize,
    fresh: impl Fn() -> bool,
) -> Option<String> {
    let mut bytes = vec![0; limit.checked_add(1)?];
    let mut used = 0;
    while fresh() {
        let count = reader.read(&mut bytes[used..]).ok()?;
        if count == 0 {
            bytes.truncate(used);
            if !fresh() || !bytes.is_ascii() {
                return None;
            }
            return String::from_utf8(bytes).ok();
        }
        used = used.checked_add(count)?;
        if used > limit {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, io};

    struct Stream<'a> {
        bytes: &'a [u8],
        calls: &'a Cell<u64>,
        interrupt_at: Option<u64>,
    }

    impl Read for Stream<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.calls.set(self.calls.get() + 1);
            if self.interrupt_at == Some(self.calls.get()) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.bytes.read(&mut buf[..1])
        }
    }

    #[test]
    fn late_header_or_body_including_late_eof_never_publishes_a_prefix() {
        let calls = Cell::new(0);
        let stream = |bytes| Stream {
            bytes,
            calls: &calls,
            interrupt_at: None,
        };
        let fresh = || calls.get() < 5;
        assert_eq!(snapshot(stream(b"H"), 1, fresh).as_deref(), Some("H"));
        assert_eq!(calls.get(), 2);
        // The row shares the time already spent on the header. Its final
        // EOF is late even though the last byte arrived in time.
        assert_eq!(snapshot(stream(b"AB"), 2, fresh), None);
        assert_eq!(calls.get(), 5);
        assert_eq!(snapshot(stream(b"C"), 1, fresh), None);
        assert_eq!(calls.get(), 5);
        calls.set(0);
        assert_eq!(snapshot(stream(b"0123456789"), 64, fresh), None);
        assert_eq!(calls.get(), 5);
    }

    #[test]
    fn interrupted_read_is_terminal_for_this_snapshot() {
        let calls = Cell::new(0);
        let stream = Stream {
            bytes: b"header",
            calls: &calls,
            interrupt_at: Some(2),
        };
        assert_eq!(snapshot(stream, 64, || true), None);
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn accepts_the_exact_limit_but_stops_at_one_extra_byte() {
        for limit in [64, 8192] {
            let bytes = vec![b'x'; limit + 20];
            let calls = Cell::new(0);
            let stream = Stream {
                bytes: &bytes,
                calls: &calls,
                interrupt_at: None,
            };
            assert_eq!(snapshot(stream, limit, || true), None);
            assert_eq!(calls.get(), limit as u64 + 1);
            assert_eq!(
                snapshot(&bytes[..limit], limit, || true).as_deref(),
                Some("x".repeat(limit).as_str())
            );
        }
        assert_eq!(snapshot("é".as_bytes(), 64, || true), None);
        assert_eq!(snapshot(&b""[..], usize::MAX, || true), None);
    }
}
