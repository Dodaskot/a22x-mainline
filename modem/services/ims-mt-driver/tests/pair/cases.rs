//! Shared synthetic inputs for the original code objects and the Rust replay.
//! No fixture contains a routable endpoint, subscriber, or credential.
pub const NS: u64 = 1_000_000_000;
pub const MS: u64 = 1_000_000;
pub const SDP: &str = "v=0\r\no=- 100 1 IN IP6 2001:db8::8\r\ns=-\r\nc=IN IP6 2001:db8::8\r\nt=0 0\r\nm=audio 2304 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=sendrecv\r\n";

pub fn packet(method: &str, extra: &str) -> String {
    let (body, content) = if method == "INVITE" {
        (SDP, "Content-Type: application/sdp\r\n")
    } else {
        ("", "")
    };
    format!(
        "{method} sip:target@example.invalid SIP/2.0\r\n\
        Via: SIP/2.0/UDP Peer.invalid;branch=z9hG4bKfirst\r\n\
        From: <sip:caller@example.invalid>;tag=peer\r\nTo: <sip:local@example.invalid>\r\n\
        Contact: <sip:contact@example.invalid>\r\nCall-ID: example\r\nCSeq: 17 {method}\r\n\
        {extra}{content}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

pub type Stamp = Option<(i64, Option<i64>)>;
pub type Times = [Option<u64>; 4];
pub type Marks = [Option<u64>; 5];

#[derive(Debug)]
pub enum Case {
    Codes(String),
    Relation(String, String),
    Clock {
        boot: u64,
        mono: u64,
        error: Option<&'static str>,
    },
    Age(String, Option<f64>),
    Arrival(Stamp),
    Timing(Stamp, Stamp, Times),
    Offer {
        invite: String,
        stamp: Stamp,
        wall: Option<f64>,
        start: Option<u64>,
        marks: Marks,
        reliable: bool,
        qos: bool,
    },
    Queue(Queue),
}

#[derive(Debug)]
pub struct Queue {
    pub invite: String,
    pub pending: Vec<String>,
    pub available: Vec<String>,
    /// Expected selected index and number of synchronous reads, including
    /// the first empty read. Record indices refer to pending then available.
    pub python: (Option<usize>, usize),
    pub rust: (Option<usize>, usize),
}

impl Queue {
    pub fn all(&self) -> impl Iterator<Item = &str> {
        self.pending
            .iter()
            .chain(&self.available)
            .map(String::as_str)
    }
    pub fn stamp(i: usize, message: &str) -> Stamp {
        if message.starts_with("INVITE ") || message.starts_with("CANCEL ") {
            Some((500_000 + i as i64, Some(i as i64)))
        } else {
            None
        }
    }
    pub fn expected(&self, pair: (Option<usize>, usize)) -> String {
        let (selected, reads) = pair;
        let taken = reads.min(self.available.len());
        let pending: Vec<_> = (0..self.pending.len() + taken)
            .filter(|i| Some(*i) != selected)
            .collect();
        queue_result(selected, pending, reads, self.available.len() - taken)
    }
}

pub fn queue_result(
    selected: Option<usize>,
    pending: Vec<usize>,
    reads: usize,
    unread: usize,
) -> String {
    format!("selected={selected:?} pending={pending:?} reads={reads} unread={unread}")
}

pub fn matrix(mut emit: impl FnMut(&'static str, &'static str, Case)) {
    use Case::*;
    let offer = packet("INVITE", "");
    let cancel = packet("CANCEL", "");
    for (name,value) in [
        ("none",""),
        ("bounds","Reason: SIP;cause=100,Q.850;cause=127\r\n"),
        ("bounds_reverse","Reason: sip;CAUSE=699,q.850;cause=001\r\n"),
        ("duplicates","Reason: SIP;cause=488;cause=488, Q.850;cause=019\r\nReason: q.850;cause=19\r\n"),
        ("conflict","Reason: SIP;cause=480;cause=486,Q.850;cause=19\r\nReason: SIP;cause=480,Q.850;cause=21\r\n"),
        ("invalid","Reason: SIP;cause=099;cause=700;cause=+400;cause=4000,Q.850;cause=0;cause=128;cause=0021\r\n"),
        ("ignore_text","Reason: SIP;text=\"hidden, Q.850;cause=16; \\\"masked\\\"\";cause = 487,unknown;cause=488\r\n"),
        ("folded","ReAsOn: SIP;\r\n\tcause =\t503, \r\n Q.850 ; cause = 16\r\n"),
        ("unterminated","Reason: SIP;cause=486,Q.850;text=\"unfinished;cause=16\r\n"),
        ("quoted_cause","Reason: SIP;cause=\"486\",Q.850;cause=31;other=1\r\n"),
        ("body_only","\r\nReason: SIP;cause=480\r\n"),
        ("before_body","Reason: Q.850;cause=16\r\n\r\nReason: Q.850;cause=21\r\n"),
    ] {emit("cancel_codes",name,Codes(packet("CANCEL",value)));}
    for (name, text) in [
        ("exact", cancel.clone()),
        (
            "case_host",
            cancel
                .replace("Peer.invalid", "PEER.INVALID")
                .replace("UDP", "TCP"),
        ),
        (
            "cseq_padding",
            cancel.replace("17 CANCEL", "0000000017\tCANCEL"),
        ),
        ("seq", cancel.replace("17 CANCEL", "18 CANCEL")),
        ("method_case", cancel.replace("17 CANCEL", "17 cancel")),
        (
            "too_long",
            cancel.replace("17 CANCEL", "00000000017 CANCEL"),
        ),
        ("bad_top", cancel.replace("Peer.invalid", "not valid")),
        ("malformed_protocol", cancel.replace("UDP", "UDP/extra")),
        ("missing_branch", cancel.replace("branch=", "other=")),
        (
            "duplicate_branch",
            cancel.replace("first", "first;branch=z9hG4bKfirst"),
        ),
        ("bad_cookie", cancel.replace("z9hG4bK", "Z9hG4bK")),
        (
            "foreign",
            cancel
                .replace("first", "later")
                .replace("17 CANCEL", "18 CANCEL"),
        ),
        ("compact", cancel.replace("Via:", "v:")),
        (
            "long_precedence",
            cancel.replace("Via:", "v: SIP/2.0/UDP other;branch=z9hG4bKsecond\r\nVia:"),
        ),
        (
            "quoted_via",
            cancel.replace(";branch=", ";param=\"x,y;\\\"quoted\\\"\";BRANCH = "),
        ),
        (
            "second_via",
            cancel.replace("first", "first, SIP/2.0/UDP other;branch=z9hG4bKlast"),
        ),
        (
            "quoted_unfinished",
            cancel.replace("first", "first;field=\"broken"),
        ),
    ] {
        emit("cancel_relation", name, Relation(offer.clone(), text));
    }
    for (name, boot, mono, error) in [
        ("zero", 0, 0, None),
        ("subsecond", 123_456_789, 111, None),
        ("suspend", 95 * NS + 125 * MS, 2 * NS, None),
        ("large", 4_000_000 * NS, 1, None),
        ("os", 0, 0, Some("OSError")),
        ("absent", 0, 0, Some("AttributeError")),
        ("type", 0, 0, Some("TypeError")),
        ("value", 0, 0, Some("ValueError")),
        ("overflow", 0, 0, Some("OverflowError")),
    ] {
        for method in ["elapsed", "mt_clock"] {
            emit(method, name, Clock { boot, mono, error });
        }
    }
    let dated = |s: &str| packet("INVITE", &format!("Date: {s}\r\n"));
    let date = "Thu, 01 Jan 1970 00:00:00 GMT";
    for (name, wall) in [
        ("future", -2.001),
        ("skew", -2.0),
        ("now", 0.0),
        ("short", 2.999),
        ("three", 3.0),
        ("recent", 14.99),
        ("fifteen", 15.0),
        ("late", 45.999),
        ("old", 46.0),
    ] {
        emit("offer_age", name, Age(dated(date), Some(wall)));
    }
    for (name, day, wall) in [
        ("leap", "Tue, 29 Feb 2000 00:00:00 GMT", 951_782_400.0),
        ("non_leap", "Sat, 29 Feb 1900 00:00:00 GMT", 0.0),
        ("prior", "Xyz, 31 dEc 1969 23:59:59 GMT", 0.0),
        ("zero_year", "Sat, 01 Jan 0000 00:00:00 GMT", 946_684_800.0),
        ("short_year", "Wed, 01 Jan 0069 00:00:00 GMT", -31_536_000.0),
        ("bad_month", "Tue, 29 Foo 2000 00:00:00 GMT", 0.0),
        ("bad_day", "Tue, 31 Apr 2020 00:00:00 GMT", 0.0),
        ("bad_second", "Tue, 02 Mar 2001 00:00:60 GMT", 0.0),
        ("bad_time", "Tue, 02 Mar 2001 09:00:07 UTC", 0.0),
        ("bad_shape", "Thu, 1 Jan 1970 00:00:00 GMT", 0.0),
        ("two_parts", "Thu, 01 Jan 1970 00:00000 GMT", 0.0),
        ("not_ascii", "Thu, 01 Jän 1970 00:00:00 GMT", 0.0),
    ] {
        emit("offer_age", name, Age(dated(day), Some(wall)));
    }
    emit("offer_age", "absent", Age(offer.clone(), None));
    emit("offer_age", "wall_lost", Age(dated(date), None));
    emit(
        "offer_age",
        "duplicate",
        Age(
            packet("INVITE", &format!("Date: {date}\r\nDate: {date}\r\n")),
            Some(0.0),
        ),
    );
    emit(
        "offer_age",
        "body",
        Age(
            packet("INVITE", &format!("\r\nDate: {date}\r\n")),
            Some(0.0),
        ),
    );
    for (name, stamp) in [
        ("absent", None),
        ("unknown", Some((40, None))),
        ("zero", Some((0, Some(0)))),
        ("age_equal", Some((200, Some(200)))),
        ("valid", Some((500, Some(45)))),
        ("negative_age", Some((330, Some(-1)))),
        ("negative_rx", Some((-1, Some(0)))),
        ("older_than_boot", Some((120, Some(121)))),
    ] {
        emit("arrival", name, Arrival(stamp));
    }
    let input = Some((1_050_000_000, Some(10_000_000)));
    let end = Some((2_070_000_000, Some(40_000_000)));
    let ordinary = [
        Some(1100 * MS),
        Some(2300 * MS),
        Some(1450 * MS),
        Some(1460 * MS),
    ];
    for (name, i, c, t) in [
        ("normal", input, end, ordinary),
        ("sink_failure", input, end, ordinary),
        ("missing", None, None, [None; 4]),
        (
            "missing_dispatch",
            input,
            end,
            [None, None, Some(1450 * MS), Some(1460 * MS)],
        ),
        (
            "no_ring",
            input,
            end,
            [Some(1100 * MS), Some(2300 * MS), None, None],
        ),
        ("unknown_age", Some((1_050_000_000, None)), end, ordinary),
        (
            "late",
            Some((0, Some(60_000_000_000))),
            end,
            [Some(60 * NS), Some(64 * NS), Some(120 * NS), Some(180 * NS)],
        ),
        (
            "near_limit",
            Some((0, Some(59_999_999_999))),
            None,
            [
                Some(60 * NS - 1),
                None,
                Some(120 * NS - 2),
                Some(180 * NS - 3),
            ],
        ),
        (
            "negative",
            input,
            end,
            [
                Some(1000 * MS),
                Some(1900 * MS),
                Some(800 * MS),
                Some(700 * MS),
            ],
        ),
        (
            "floor",
            input,
            end,
            [
                Some(1050 * MS + 999_999),
                Some(2070 * MS),
                Some(1051 * MS + 999_999),
                Some(1053 * MS),
            ],
        ),
    ] {
        emit("report_mt_timing", name, Timing(i, c, t));
    }
    let marks = [
        Some(1120 * MS),
        Some(1120 * MS),
        Some(1250 * MS),
        Some(1450 * MS),
        Some(2030 * MS),
    ];
    for (name, invite, stamp, wall, start, marks, reliable, qos) in [
        (
            "sink_failure",
            dated(date),
            input,
            Some(4.0),
            Some(1100 * MS),
            marks,
            false,
            false,
        ),
        (
            "normal",
            dated(date),
            input,
            Some(4.0),
            Some(1100 * MS),
            marks,
            false,
            false,
        ),
        (
            "history",
            packet("INVITE", "History-Info: <sip:private@example.invalid>\r\n"),
            input,
            None,
            Some(1100 * MS),
            marks,
            true,
            false,
        ),
        (
            "diversion",
            packet("INVITE", "History-Info: \r\nDiversion: test\r\n"),
            input,
            None,
            Some(1100 * MS),
            marks,
            true,
            true,
        ),
        (
            "unknown",
            dated(date),
            None,
            None,
            None,
            [None; 5],
            false,
            true,
        ),
        (
            "late",
            dated(date),
            Some((0, Some(0))),
            Some(70.0),
            Some(0),
            [
                Some(60 * NS),
                Some(0),
                Some(60 * NS - 1),
                Some(60 * NS),
                Some(60 * NS - 1),
            ],
            true,
            true,
        ),
        (
            "negative",
            offer.clone(),
            input,
            None,
            Some(2 * NS),
            [Some(NS), Some(2 * NS), Some(NS), Some(0), Some(1)],
            true,
            false,
        ),
        (
            "early_cancel",
            dated(date),
            input,
            Some(4.0),
            Some(1100 * MS),
            [
                Some(1120 * MS),
                Some(1120 * MS),
                None,
                None,
                Some(2030 * MS),
            ],
            false,
            false,
        ),
        (
            "invalid_age",
            dated(date),
            Some((15, Some(25))),
            Some(-3.0),
            None,
            marks,
            false,
            false,
        ),
    ] {
        emit(
            "report_offer",
            name,
            Offer {
                invite,
                stamp,
                wall,
                start,
                marks,
                reliable,
                qos,
            },
        );
    }
    queues(|name, q| {
        assert!(q.python.1 <= 8 && q.rust.1 <= 8);
        emit("Ims.queued_cancel", name, Queue(q))
    });
}

fn queues(mut emit: impl FnMut(&'static str, Queue)) {
    let offer = packet("INVITE", "");
    let cancel = packet("CANCEL", "");
    let other = cancel.replace("example\r\n", "other\r\n");
    let wrong = cancel.replace("first", "wrong");
    let seq = cancel.replace("17 CANCEL", "16 CANCEL");
    let response =
        "SIP/2.0 200 OK\r\nCall-ID: example\r\nCSeq: 17 CANCEL\r\nContent-Length: 0\r\n\r\n"
            .to_owned();
    let options = packet("OPTIONS", "");
    let compact = |s: &str| s.replace("Call-ID:", "i:").replace("Via:", "v:");
    let branch = |s: &str| {
        s.replace(
            "Via:",
            "v: SIP/2.0/UDP Peer.invalid;branch=z9hG4bKwrong\r\nVia:",
        )
    };
    let dup_call = |s: &str| s.replace("CSeq:", "Call-ID: other\r\nCSeq:");
    let dup_seq = |s: &str| s.replace("Content-Length:", "CSeq: 17 INVITE\r\nContent-Length:");
    let compact_duplicate = |s: &str| s.replace("CSeq:", "i: other\r\nCSeq:");
    let mut add =
        |name, invite: String, pending: Vec<String>, available: Vec<String>, python, rust| {
            emit(
                name,
                Queue {
                    invite,
                    pending,
                    available,
                    python,
                    rust,
                },
            )
        };
    let found = (Some(0), 0);
    let absent = (None, 0);
    let read_none = (None, 1);
    add(
        "first",
        offer.clone(),
        vec![cancel.clone(), cancel.clone()],
        vec![wrong.clone()],
        found,
        found,
    );
    add(
        "pending_middle",
        offer.clone(),
        vec![
            other.clone(),
            wrong.clone(),
            cancel.clone(),
            options.clone(),
        ],
        vec![seq.clone()],
        (Some(2), 0),
        (Some(2), 0),
    );
    add(
        "network",
        offer.clone(),
        vec![options.clone()],
        vec![
            response,
            seq,
            wrong.clone(),
            other.clone(),
            cancel.clone(),
            cancel.clone(),
        ],
        (Some(5), 5),
        (Some(5), 5),
    );
    add(
        "late",
        offer.clone(),
        vec![],
        vec![wrong.clone(), other.clone()],
        (None, 3),
        (None, 3),
    );
    add("empty", offer.clone(), vec![], vec![], read_none, read_none);
    add(
        "full",
        offer.clone(),
        vec![other.clone(); 32],
        vec![cancel.clone()],
        absent,
        absent,
    );
    let mut full = vec![other.clone(); 31];
    full.push(cancel.clone());
    add(
        "full_match",
        offer.clone(),
        full,
        vec![wrong.clone()],
        (Some(31), 0),
        (Some(31), 0),
    );
    add(
        "one_space",
        offer.clone(),
        vec![other.clone(); 31],
        vec![wrong.clone(), cancel.clone()],
        (None, 1),
        (None, 1),
    );
    let mut eight = vec![other.clone(); 7];
    eight.push(cancel.clone());
    add(
        "eighth",
        offer.clone(),
        vec![],
        eight.clone(),
        (Some(7), 8),
        (Some(7), 8),
    );
    eight.insert(0, wrong);
    add(
        "ninth",
        offer.clone(),
        vec![options],
        eight,
        (None, 8),
        (None, 8),
    );
    add(
        "padded",
        offer.clone(),
        vec![cancel.replace("17 CANCEL", "0000000017\tCANCEL")],
        vec![],
        found,
        found,
    );
    add(
        "ten_digits",
        offer.replace("17 INVITE", "9999999999 INVITE"),
        vec![cancel.replace("17 CANCEL", "9999999999 CANCEL")],
        vec![],
        found,
        found,
    );
    add(
        "zero",
        offer.replace("17 INVITE", "0 INVITE"),
        vec![cancel.replace("17 CANCEL", "0 CANCEL")],
        vec![],
        found,
        found,
    );
    add(
        "missing_branch",
        offer.replace("branch=", "other="),
        vec![cancel.clone()],
        vec![cancel.clone()],
        absent,
        absent,
    );
    add(
        "missing_id",
        offer.replace("Call-ID:", "Unknown:"),
        vec![cancel.clone()],
        vec![cancel.clone()],
        absent,
        absent,
    );
    add(
        "malformed_cseq",
        offer.replace("17 INVITE", "x INVITE"),
        vec![cancel.clone()],
        vec![cancel.clone()],
        absent,
        absent,
    );
    add(
        "compact",
        compact(&offer),
        vec![compact(&cancel)],
        vec![],
        absent,
        found,
    );
    add(
        "compact_invite",
        compact(&offer),
        vec![cancel.clone()],
        vec![],
        absent,
        found,
    );
    add(
        "compact_cancel",
        offer.clone(),
        vec![compact(&cancel)],
        vec![],
        read_none,
        found,
    );
    add(
        "short_id",
        offer.clone(),
        vec![cancel.replace("Call-ID:", "i:")],
        vec![],
        read_none,
        found,
    );
    add(
        "short_via",
        offer.clone(),
        vec![cancel.replace("Via:", "v:")],
        vec![],
        read_none,
        found,
    );
    add(
        "top_via_invite",
        branch(&offer),
        vec![cancel.clone()],
        vec![],
        found,
        read_none,
    );
    add(
        "top_via_cancel",
        offer.clone(),
        vec![branch(&cancel)],
        vec![],
        found,
        read_none,
    );
    add(
        "multiple_call_id_invite",
        dup_call(&offer),
        vec![cancel.clone()],
        vec![],
        found,
        absent,
    );
    add(
        "multiple_call_id_cancel",
        offer.clone(),
        vec![dup_call(&cancel)],
        vec![],
        found,
        read_none,
    );
    add(
        "multiple_id_mixed",
        offer.clone(),
        vec![compact_duplicate(&cancel)],
        vec![cancel.clone()],
        found,
        (Some(1), 1),
    );
    add(
        "multiple_cseq_invite",
        dup_seq(&offer),
        vec![cancel.clone()],
        vec![],
        found,
        absent,
    );
    add(
        "multiple_cseq_cancel",
        offer.clone(),
        vec![dup_seq(&cancel)],
        vec![],
        found,
        read_none,
    );
    add(
        "ambiguous_network",
        offer,
        vec![other],
        vec![dup_call(&cancel), cancel],
        (Some(1), 1),
        (Some(2), 2),
    );
}
