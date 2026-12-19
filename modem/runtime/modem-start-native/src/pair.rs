// SPDX-License-Identifier: GPL-2.0-or-later
//! The C19 pair, ported line by line from the qualified C helper
//! (c19_pair.c, SHA-256 f816fb47…, c19_pair.so 4ca40f48…) so the starter
//! needs no dlopen and can be linked statically (W10). Same outcomes, same
//! limits, same edge grammar, same unsigned arithmetic as the C code.

pub(crate) const ENTRY_NS: u64 = 1_000_000;
pub(crate) const RETURN_NS: u64 = 2_000_000;
const FLIGHT_LIMIT: u64 = 35_000_000;
pub(crate) const EDGE_CAP: usize = 8192;

pub(crate) const BAD_ARGUMENT: i32 = 0;
pub(crate) const DEADLINE_BEFORE_RESTORE: i32 = 1;
pub(crate) const RESTORE_RETURN_UNKNOWN: i32 = 2;
pub(crate) const EDGE_READ_FAILED: i32 = 3;
pub(crate) const EDGE_INVALID: i32 = 4;
pub(crate) const ENTRY_LATE: i32 = 5;
pub(crate) const UNPARK_RETURN_UNKNOWN: i32 = 6;
pub(crate) const UNPARK_LATE: i32 = 7;
pub(crate) const COMPLETED: i32 = 8;

/// The C struct pair_record, field for field.
#[repr(C)]
pub(crate) struct Pair {
    pub outcome: i32,
    pub restore_attempted: i32,
    pub unpark_attempted: i32,
    pub restore_errno: i32,
    pub edge_errno: i32,
    pub unpark_errno: i32,
    pub restore_count: i64,
    pub unpark_count: i64,
    pub restore_begin: u64,
    pub restore_end: u64,
    pub edge_read_begin: u64,
    pub edge_read_end: u64,
    pub flight0_end: u64,
    pub unpark_begin: u64,
    pub unpark_end: u64,
    pub edge_len: u64,
    pub edge: [u8; EDGE_CAP],
}

impl Pair {
    /// memset(r, 0, sizeof(*r)).
    fn reset(&mut self) {
        self.outcome = 0;
        self.restore_attempted = 0;
        self.unpark_attempted = 0;
        self.restore_errno = 0;
        self.edge_errno = 0;
        self.unpark_errno = 0;
        self.restore_count = 0;
        self.unpark_count = 0;
        self.restore_begin = 0;
        self.restore_end = 0;
        self.edge_read_begin = 0;
        self.edge_read_end = 0;
        self.flight0_end = 0;
        self.unpark_begin = 0;
        self.unpark_end = 0;
        self.edge_len = 0;
        self.edge.fill(0);
    }

    pub(crate) fn zeroed() -> Box<Self> {
        Box::new(Self {
            outcome: 0,
            restore_attempted: 0,
            unpark_attempted: 0,
            restore_errno: 0,
            edge_errno: 0,
            unpark_errno: 0,
            restore_count: 0,
            unpark_count: 0,
            restore_begin: 0,
            restore_end: 0,
            edge_read_begin: 0,
            edge_read_end: 0,
            flight0_end: 0,
            unpark_begin: 0,
            unpark_end: 0,
            edge_len: 0,
            edge: [0; EDGE_CAP],
        })
    }
}

/// struct io: the clock and the two single system calls. Each returns what
/// the C call returned: a count, or -1 with the errno.
pub(crate) trait Io {
    fn now(&mut self) -> u64;
    fn write_once(&mut self, fd: i32, data: &[u8]) -> (isize, i32);
    fn read_once(&mut self, fd: i32, buf: &mut [u8]) -> (isize, i32);
}

pub(crate) struct Real;

impl Io for Real {
    fn now(&mut self) -> u64 {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: t is a valid out parameter for the duration of the call.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) } != 0 {
            return 0;
        }
        (t.tv_sec as u64)
            .wrapping_mul(1_000_000_000)
            .wrapping_add(t.tv_nsec as u64)
    }
    fn write_once(&mut self, fd: i32, data: &[u8]) -> (isize, i32) {
        // SAFETY: data is a live slice; the kernel reads at most its length.
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        (n, errno(n))
    }
    fn read_once(&mut self, fd: i32, buf: &mut [u8]) -> (isize, i32) {
        // SAFETY: buf is a live, writable slice of the given length.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        (n, errno(n))
    }
}

fn errno(n: isize) -> i32 {
    if n < 0 {
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
    } else {
        0
    }
}

struct Input<'a> {
    rest: &'a [u8],
}

impl Input<'_> {
    fn take(&mut self, s: &[u8]) -> bool {
        if self.rest.len() < s.len() || &self.rest[..s.len()] != s {
            return false;
        }
        self.rest = &self.rest[s.len()..];
        true
    }
    fn number(&mut self, term: u8) -> Option<u64> {
        let mut n: u64 = 0;
        if self.rest.first().is_none_or(|c| !c.is_ascii_digit()) {
            return None;
        }
        while let Some(&c) = self.rest.first() {
            if !c.is_ascii_digit() {
                break;
            }
            let d = u64::from(c - b'0');
            if n > (u64::MAX - d) / 10 {
                return None;
            }
            n = n * 10 + d;
            self.rest = &self.rest[1..];
        }
        if self.rest.first() != Some(&term) {
            return None;
        }
        self.rest = &self.rest[1..];
        Some(n)
    }
}

const HEADER: &[u8] = b"format=A22X_C18_EDGE_V1\nenabled=1\nepoch_count=1\nsubmitted=1\ntouched=1\n\
closed=1\nrollback=0\nrestored=0\nfinished=1\nerror=0\nrollback_error=0\n\
release_error=0\nforward_limit_ns=35000000\n";
const NAMES: [&str; 19] = [
    "domain_in",
    "clocks_in",
    "top_in",
    "flight1",
    "top_set",
    "top_off",
    "rails",
    "top_pre_on",
    "top_clear",
    "top_on",
    "domain_on",
    "flight0",
    "domain_out",
    "clocks_out",
    "rb_domain",
    "rb_clear",
    "rb_top",
    "rb_flight0",
    "rb_final",
];

fn valid_edge(r: &mut Pair, saved: &[u32; 3]) -> bool {
    let len = (r.edge_len as usize).min(EDGE_CAP);
    let mut input = Input {
        rest: &r.edge[..len],
    };
    let (mut prior, mut flight1, mut flight0) = (r.restore_begin, 0u64, 0u64);
    if !input.take(HEADER) {
        return false;
    }
    for (i, name) in NAMES.iter().enumerate() {
        let mut v = [0u64; 8];
        if !input.take(name.as_bytes()) || !input.take(b"=") {
            return false;
        }
        for (j, slot) in v.iter_mut().enumerate() {
            match input.number(if j == 7 { b'\n' } else { b',' }) {
                Some(n) => *slot = n,
                None => return false,
            }
        }
        if i >= 14 {
            if v.iter().any(|&x| x != 0) {
                return false;
            }
            continue;
        }
        if v[0] != 1 || v[1] != 0 || v[2] == 0 || v[2] < prior || v[3] < v[2] || v[3] > r.restore_end
        {
            return false;
        }
        prior = v[3];
        let ok = match i {
            0 | 10 | 12 => !((v[4] & 1) != 0 || v[5] != 8 || (v[6] & 3) != 3 || v[7] & (1 << 21) == 0),
            1 | 13 => !(v[4] != 255 || v[5] != 255 || v[6] != 0 || v[7] != 0),
            2 | 3 | 9 | 11 => {
                if i == 3 {
                    flight1 = v[2];
                }
                if i == 11 {
                    flight0 = v[3];
                }
                !(v[4] != 0 || v[5] != 0 || v[6] != 0 || v[7] != 0)
            }
            4 | 8 => {
                !(v[4] != 0x300 || v[5] != if i == 4 { 0x300 } else { 0 } || v[6] != 0 || v[7] != 0)
            }
            5 | 7 => !(v[4] != 0x300 || v[5] != 0 || v[6] != 0 || v[7] != 0),
            6 => !(v[4] != u64::from(saved[0])
                || v[5] != u64::from(saved[1])
                || v[6] != u64::from(saved[2])
                || v[7] != 0),
            _ => true,
        };
        if !ok {
            return false;
        }
    }
    if !input.rest.is_empty() || flight0 <= flight1 || flight0 - flight1 > FLIGHT_LIMIT {
        return false;
    }
    r.flight0_end = flight0;
    true
}

/// pair_run: restore, read the edge record, check it, then unpark within
/// ENTRY_NS of the flight0 edge and return within RETURN_NS.
pub(crate) fn run(
    io: &mut impl Io,
    control: i32,
    edge: i32,
    parked: i32,
    saved: &[u32; 3],
    deadline: u64,
    r: &mut Pair,
) -> i32 {
    let outcome = run_inner(io, control, edge, parked, saved, deadline, r);
    r.outcome = outcome;
    outcome
}

fn run_inner(
    io: &mut impl Io,
    control: i32,
    edge: i32,
    parked: i32,
    saved: &[u32; 3],
    deadline: u64,
    r: &mut Pair,
) -> i32 {
    r.reset();
    r.restore_count = -1;
    r.unpark_count = -1;
    if control < 0
        || edge < 0
        || parked < 0
        || control == edge
        || edge == parked
        || control == parked
        || deadline == 0
        || !(0x30..=0xbf).contains(&saved[0])
        || !(0x30..=0xbf).contains(&saved[1])
        || saved[2] == 0
        || saved[2] > 0x7f
    {
        return BAD_ARGUMENT;
    }
    r.restore_begin = io.now();
    if r.restore_begin == 0 || r.restore_begin >= deadline {
        return DEADLINE_BEFORE_RESTORE;
    }
    r.restore_attempted = 1;
    let (n, err) = io.write_once(control, b"restore 1\n");
    if n < 0 {
        r.restore_errno = err;
    }
    r.restore_count = n as i64;
    r.restore_end = io.now();
    if n != 10 || r.restore_end < r.restore_begin {
        return RESTORE_RETURN_UNKNOWN;
    }
    r.edge_read_begin = io.now();
    if r.edge_read_begin < r.restore_end {
        return EDGE_READ_FAILED;
    }
    while (r.edge_len as usize) < EDGE_CAP {
        let at = r.edge_len as usize;
        let (n, err) = io.read_once(edge, &mut r.edge[at..]);
        if n < 0 {
            r.edge_errno = err;
            return EDGE_READ_FAILED;
        }
        if n == 0 {
            break;
        }
        if n as usize > EDGE_CAP - at {
            return EDGE_READ_FAILED;
        }
        r.edge_len += n as u64;
    }
    r.edge_read_end = io.now();
    if r.edge_len as usize >= EDGE_CAP || r.edge_read_end < r.edge_read_begin {
        return EDGE_READ_FAILED;
    }
    if !valid_edge(r, saved) {
        return EDGE_INVALID;
    }
    r.unpark_begin = io.now();
    if r.unpark_begin < r.edge_read_end
        || r.unpark_begin >= deadline
        || r.unpark_begin.wrapping_sub(r.flight0_end) > ENTRY_NS
    {
        return ENTRY_LATE;
    }
    r.unpark_attempted = 1;
    let (n, err) = io.write_once(parked, b"0\n");
    if n < 0 {
        r.unpark_errno = err;
    }
    r.unpark_count = n as i64;
    r.unpark_end = io.now();
    if n != 2 || r.unpark_end < r.unpark_begin {
        return UNPARK_RETURN_UNKNOWN;
    }
    if r.unpark_end >= deadline || r.unpark_end.wrapping_sub(r.flight0_end) > RETURN_NS {
        return UNPARK_LATE;
    }
    COMPLETED
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVED: [u32; 3] = [0x40, 0x50, 0x10];

    /// A well-formed edge record whose flight0 edge ends at `flight0`.
    fn record(base: u64, flight0: u64) -> String {
        let mut text = String::from_utf8(HEADER.to_vec()).unwrap();
        let mut t = base;
        for (i, name) in NAMES.iter().enumerate() {
            if i >= 14 {
                text.push_str(&format!("{name}=0,0,0,0,0,0,0,0\n"));
                continue;
            }
            let (a, b) = (t + 1, if i == 11 { flight0 } else { t + 2 });
            t = b;
            let tail = match i {
                0 | 10 | 12 => format!("0,8,3,{}", 1u64 << 21),
                1 | 13 => "255,255,0,0".into(),
                4 => "768,768,0,0".into(),
                8 => "768,0,0,0".into(),
                5 | 7 => "768,0,0,0".into(),
                6 => format!("{},{},{},0", SAVED[0], SAVED[1], SAVED[2]),
                _ => "0,0,0,0".into(),
            };
            text.push_str(&format!("{name}=1,0,{a},{b},{tail}\n"));
        }
        text
    }

    struct Fake {
        clock: Vec<u64>,
        edge: Vec<u8>,
        writes: Vec<(i32, Vec<u8>)>,
        short_unpark: bool,
    }

    impl Io for Fake {
        fn now(&mut self) -> u64 {
            if self.clock.len() > 1 {
                self.clock.remove(0)
            } else {
                self.clock[0]
            }
        }
        fn write_once(&mut self, fd: i32, data: &[u8]) -> (isize, i32) {
            self.writes.push((fd, data.to_vec()));
            if fd == 5 && self.short_unpark {
                return (-1, libc::EIO);
            }
            (data.len() as isize, 0)
        }
        fn read_once(&mut self, _fd: i32, buf: &mut [u8]) -> (isize, i32) {
            let n = self.edge.len().min(buf.len());
            buf[..n].copy_from_slice(&self.edge[..n]);
            self.edge.drain(..n);
            (n as isize, 0)
        }
    }

    fn fake(edge: String, clock: Vec<u64>) -> Fake {
        Fake {
            clock,
            edge: edge.into_bytes(),
            writes: vec![],
            short_unpark: false,
        }
    }

    #[test]
    fn a_complete_pair_unparks_once_within_both_limits() {
        // restore_begin 100, restore_end 1000, read 1000..1100, unpark 1200..1300.
        let mut io = fake(record(100, 900), vec![100, 1000, 1000, 1100, 1200, 1300]);
        let mut r = Pair::zeroed();
        assert_eq!(run(&mut io, 3, 4, 5, &SAVED, 10_000_000, &mut r), COMPLETED);
        assert_eq!(r.outcome, COMPLETED);
        assert_eq!(r.flight0_end, 900);
        assert_eq!((r.restore_count, r.unpark_count), (10, 2));
        assert_eq!(io.writes, vec![(3, b"restore 1\n".to_vec()), (5, b"0\n".to_vec())]);
    }

    #[test]
    fn late_entry_never_unparks() {
        let late = 900 + ENTRY_NS + 1;
        let mut io = fake(record(100, 900), vec![100, 1000, 1000, 1100, late]);
        let mut r = Pair::zeroed();
        assert_eq!(run(&mut io, 3, 4, 5, &SAVED, u64::MAX, &mut r), ENTRY_LATE);
        assert_eq!((r.unpark_attempted, r.unpark_count), (0, -1));
        assert_eq!(io.writes.len(), 1);
    }

    #[test]
    fn late_return_and_failed_unpark_are_reported() {
        let end = 900 + RETURN_NS + 1;
        let mut io = fake(record(100, 900), vec![100, 1000, 1000, 1100, 1200, end]);
        let mut r = Pair::zeroed();
        assert_eq!(run(&mut io, 3, 4, 5, &SAVED, u64::MAX, &mut r), UNPARK_LATE);
        let mut io = fake(record(100, 900), vec![100, 1000, 1000, 1100, 1200, 1300]);
        io.short_unpark = true;
        let mut r = Pair::zeroed();
        assert_eq!(run(&mut io, 3, 4, 5, &SAVED, u64::MAX, &mut r), UNPARK_RETURN_UNKNOWN);
        assert_eq!(r.unpark_errno, libc::EIO);
    }

    #[test]
    fn arguments_deadline_and_edge_grammar_are_checked() {
        let mut r = Pair::zeroed();
        let mut io = fake(record(100, 900), vec![100]);
        assert_eq!(run(&mut io, 3, 3, 5, &SAVED, 1, &mut r), BAD_ARGUMENT);
        assert_eq!(run(&mut io, 3, 4, 5, &[0x2f, 0x50, 1], 1, &mut r), BAD_ARGUMENT);
        assert_eq!(run(&mut io, 3, 4, 5, &[0x40, 0x50, 0x80], 1, &mut r), BAD_ARGUMENT);
        assert_eq!(run(&mut io, 3, 4, 5, &SAVED, 100, &mut r), DEADLINE_BEFORE_RESTORE);
        for bad in [
            record(100, 900).replace("rails=1", "rails=2"),
            record(100, 900).replace("format=A22X", "format=B22X"),
            record(100, 900) + "x",
            record(100, 900).replace("rb_final=0", "rb_final=1"),
            record(100, 100 + 35_000_000 + 100),
            record(100, 900).replace(",768,0,0,0\ntop_on", ",768,1,0,0\ntop_on"),
        ] {
            let mut io = fake(bad, vec![100, u64::MAX / 2, u64::MAX / 2, u64::MAX / 2]);
            let mut r = Pair::zeroed();
            assert_eq!(run(&mut io, 3, 4, 5, &SAVED, u64::MAX, &mut r), EDGE_INVALID);
        }
    }

    #[test]
    fn a_full_edge_buffer_is_a_failed_read() {
        let mut io = fake("x".repeat(EDGE_CAP), vec![100, 1000, 1000, 1100]);
        let mut r = Pair::zeroed();
        assert_eq!(run(&mut io, 3, 4, 5, &SAVED, u64::MAX, &mut r), EDGE_READ_FAILED);
    }

    #[test]
    fn the_layout_matches_the_c_record() {
        assert_eq!(std::mem::size_of::<Pair>(), 6 * 4 + 2 * 8 + 8 * 8 + EDGE_CAP);
    }
}
