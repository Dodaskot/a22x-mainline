//! Offline public API checks. No transport, filesystem witnesses or subscriber data.
use a22x_cb_core::*;
use a22x_telephony::{
    backend::Outcome,
    subscription::{Binding, Slot},
    Error,
};

#[path = "contract/page.rs"]
mod page;
#[path = "contract/policy.rs"]
mod policy;
#[path = "contract/state.rs"]
mod state;

const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const INVOCATION: &str = "0123456789abcdef0123456789abcdef";
const STATUS: &str = "SIM1 READY events=3 latest=READY query=INIT\n";
const STATE: &str = "stop=0 blocked=0 finished=0 error=0 registered=4 domain=2 state=2 t_first=7\n";
const REPORTS: &str = "{\"PLMN\": \"00102\"}\n";
const CONDITIONS: Conditions = Conditions {
    owns_bus_name: true,
    identity_received: true,
    sim_ready: true,
    radio_off: false,
};

const ID: FileIdentity = FileIdentity {
    device: 8,
    inode: 12,
};

fn stamp(data: &[u8]) -> FileStamp {
    FileStamp {
        identity: ID,
        regular: true,
        uid: 0,
        links: 1,
        mode: 0o400,
        size: data.len() as u64,
        ctime_ns: 53,
        mtime_ns: 51,
    }
}

fn context() -> CBContext {
    cb_context("00101", STATUS, STATE, REPORTS).unwrap()
}

fn profile(issued: u64) -> String {
    r#"{"version":1,"slot":1,"invocation":"INVOCATION","issued_ns":ISSUED,"expires_ns":20000000000,
        "home":"00101","serving":"00102","roaming":false,"first_ms":7,"sim_events":3,
        "rules":[{"home":"00101","serving":"00102","roaming":false,"ranges":[[0,1],[259,65535]]}]}"#
        .replace("INVOCATION", INVOCATION)
        .replace("ISSUED", &issued.to_string())
}

fn check(data: &str, sampled_ns: u64) -> Check<'_> {
    let raw = data.as_bytes();
    Check {
        document: Document::checked(raw, stamp(raw), stamp(raw), ID),
        context: context().active(CONDITIONS),
        sampled_ns,
    }
}

fn request(data: &str, now: u64) -> Request<'_> {
    Request {
        mode: "local-v1",
        invocation: INVOCATION,
        first: check(data, now - 1),
        boundary: Boundary::Dedicated("v1 0 0\n"),
        second: check(data, now),
    }
}

fn frame(serial: u16, channel: u16, pp: u8, text: &str) -> [u8; 90] {
    let mut raw = [0; 90];
    raw[..2].copy_from_slice(&[1, 88]);
    raw[2..4].copy_from_slice(&serial.to_be_bytes());
    raw[4..6].copy_from_slice(&channel.to_be_bytes());
    raw[6..8].copy_from_slice(&[0x48, pp]);
    for (out, ch) in raw[8..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(text.encode_utf16())
    {
        *out = ch.to_be_bytes();
    }
    raw
}

fn row(seq: u64, page: &[u8]) -> String {
    let mut out = format!("{seq} 1 ipc0 040d/3 ");
    out.push_str(&const_hex(page));
    out.push('\n');
    out
}

fn const_hex(bytes: &[u8]) -> String {
    let digits = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|b| {
            [
                digits[usize::from(b >> 4)] as char,
                digits[usize::from(b & 15)] as char,
            ]
        })
        .collect()
}

#[cfg(target_arch = "x86_64")]
#[path = "contract/differential.rs"]
mod differential;
