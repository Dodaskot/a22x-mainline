//! Test-only comparison of length-prefixed synthetic vectors. Emit counts only.
#![forbid(unsafe_code)]
use a22x_inbox_core::{Clock, Entry, State as Inbox, Update};
use a22x_sms_codec_check as codec;
use a22x_sms_core::{Event, Request, State as Outbox, Step};
use a22x_telephony::{
    backend::{Backend, SmsState, State},
    subscription::{Binding, Line, LineState, Selection, Slot},
    Error,
};
use std::io::{self, Read};

struct Fields<'a>(&'a [u8]);
impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (prefix, rest) = self.0.split_at(n);
        self.0 = rest;
        prefix
    }
    fn byte(&mut self) -> u8 {
        self.take(1)[0]
    }
    fn integer(&mut self) -> u32 {
        u32::from_le_bytes(self.take(4).try_into().unwrap())
    }
    fn blob(&mut self) -> &'a [u8] {
        let n = self.integer();
        self.take(n as usize)
    }
    fn text(&mut self) -> &'a str {
        std::str::from_utf8(self.blob()).unwrap()
    }
}

fn receive(row: &mut Fields<'_>) {
    let frame = row.blob();
    let msg = codec::decode(frame).unwrap();
    if row.byte() == 0 {
        assert!(msg.is_none());
        return;
    }
    let msg = msg.unwrap();
    assert!(msg.sender == row.text() && msg.text == row.text());
    let time = row.text().replace(' ', "T");
    let tz = i16::from_le_bytes(row.take(2).try_into().unwrap());
    let sign = if tz < 0 { '-' } else { '+' };
    let mins = tz.unsigned_abs();
    assert!(msg.timestamp == format!("{time}{sign}{:02}:{:02}", mins / 60, mins % 60));
    let part = msg.group.map_or_else(String::new, |g| {
        format!("{}/{} (#{})", g.index, g.total, g.reference & 0xffff)
    });
    assert!(part == row.text());
    let expected = (row.byte() != 0).then(|| (row.integer(), row.byte(), row.byte()));
    assert!(msg.group.map(|g| (g.reference, g.total, g.index)) == expected);
    assert!(msg.pid == row.byte() && msg.dcs == row.byte());
    assert!(msg.ports.len() == usize::from(row.byte()));
    for (id, value) in msg.ports {
        assert!(id == row.byte() && value == row.blob());
    }
    let binary = (row.byte() != 0).then(|| row.blob());
    assert!(msg.binary.as_deref() == binary);
}

// Each DELIVER fixture was derived from the exact reference SUBMIT bytes.
// Simulate acceptance and reversed arrival. These are in-process events only.
fn pipeline(
    slot: Slot,
    address: &str,
    body: &str,
    options: codec::SmsOptions,
    units: &[Vec<u8>],
    row: &mut Fields<'_>,
) {
    let owner = Binding {
        slot,
        generation: 1,
    };
    let mut core = Backend::new(1.try_into().unwrap());
    core.update_line(Line {
        owner,
        state: LineState::Home,
    })
    .unwrap();
    let id = core
        .create_sms_with(
            Selection::Explicit(slot),
            address.into(),
            body.into(),
            options,
        )
        .unwrap();
    let mut out = Outbox::default();
    let intent = out.prepare(&mut core, owner, 1, 0, id).unwrap();
    let ticket = out.next(&mut core, 0).unwrap().unwrap();
    assert!(matches!(out.request(&mut core,ticket,0,0),Ok(Request::Lookup{owner:o}) if o==owner));
    let lookup = Event {
        slot,
        sequence: Some(1),
        command: 0x040a,
        kind: 2,
        data: &[1, 0x81, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    };
    assert_eq!(out.observe(&mut core, owner, 1, lookup), Ok(Step::Ready));
    for (index, unit) in units.iter().enumerate() {
        let n = index as u64 + 1;
        assert_eq!(out.next(&mut core, n), Ok(Some(ticket)));
        let Request::Submit {
            owner: o,
            centre,
            part,
        } = out.request(&mut core, ticket, n, n).unwrap()
        else {
            panic!()
        };
        assert!(o == owner && centre == [1, 0x81] && part.bytes == unit);
        assert!(usize::from(part.number) == index + 1 && usize::from(part.total) == units.len());
        let reply = Event {
            slot,
            sequence: Some(n + 1),
            command: 0x0401,
            kind: 3,
            data: &[0, 0, 0, 19],
        };
        let step = out.observe(&mut core, owner, n + 1, reply).unwrap();
        assert_eq!(
            step,
            if index + 1 == units.len() {
                Step::Confirmed { reference: 19 }
            } else {
                Step::Ready
            }
        );
    }
    let done = out.pop_completion().unwrap();
    assert!(done.intent == intent && done.result == Ok(19) && !done.uncertain);
    assert!(out.pop_completion().is_none() && out.state(&core, id) == Ok(SmsState::Sent));

    let mut inbox = Inbox::default();
    let _ = inbox.bind(owner).unwrap();
    let mut ready = Vec::new();
    let now = Clock {
        boottime_ns: 0,
        realtime_ns: 0,
    };
    for i in (0..units.len()).rev() {
        let name = format!("part{i}.sim{}.hex", slot.number());
        let entry = Entry::from_pdu(&name, 0, row.blob()).unwrap().unwrap();
        match inbox.observe(owner, now, entry).unwrap() {
            Update::Pending if units.len() > 1 => (),
            Update::Received(delivery) if units.len() == 1 => ready.push(delivery),
            _ => panic!("invalid synthetic receipt"),
        }
    }
    ready.extend(inbox.drain(0));
    assert_eq!(ready.len(), 1);
    let msg = ready.pop().unwrap();
    assert!(msg.owner == owner && msg.sender == address && msg.text == body);
    assert!(msg.missing == 0 && !msg.unattributed && msg.files.len() == units.len());
    for (i, name) in msg.files.iter().enumerate() {
        assert!(name == &format!("part{i}.sim{}.hex", slot.number()));
    }
    let id = core
        .incoming(owner, msg.id, msg.sender, Some(msg.text))
        .unwrap();
    let object = core.object(id).unwrap();
    assert!(
        object.owner == owner
            && object.text.as_deref() == Some(body)
            && object.state == State::Sms(SmsState::Received)
    );
}

fn check(row: &mut Fields<'_>) {
    match row.byte() {
        b'S' => {
            let count = row.integer() as usize;
            let skip = row.integer() as usize;
            let data = row.blob();
            let want = row.blob();
            assert!(codec::septets(data, count, skip).eq(want.iter().copied()));
            let text = a22x_gsm_codec::unpack(data, count, skip);
            if skip + count * 7 <= data.len() * 8 {
                assert!(text == codec::gsm(want.iter().copied()));
            } else {
                assert!(text.is_none());
            }
        }
        b'P' => {
            let fill = row.byte();
            let codes = row.blob();
            let packed = codec::pack7(codes, fill).unwrap();
            assert!(packed == row.blob());
            assert!(codec::septets(&packed, codes.len(), fill as usize).eq(codes.iter().copied()));
        }
        b'G' => assert!(codec::gsm(row.blob().iter().copied()).as_deref() == Some(row.text())),
        b'N' => assert!(codec::number(row.byte(), row.byte(), row.blob()).unwrap() == row.text()),
        b'B' => {
            let result = codec::bcd(row.text());
            if row.byte() != 0 {
                assert!(result.unwrap() == row.blob());
            } else {
                assert!(matches!(result, Err(Error::InvalidArgs)));
            }
        }
        b'T' => {
            let got = codec::to7(row.text());
            assert!(got.as_deref() == (row.byte() != 0).then(|| row.blob()));
        }
        b'V' => {
            let table = row.blob();
            for (i, &value) in table.iter().enumerate() {
                assert_eq!(codec::relative_validity(i as u32 + 1), Ok(value));
            }
            for bad in [0, 635041, u32::MAX] {
                assert_eq!(codec::relative_validity(bad), Err(Error::InvalidArgs));
            }
        }
        b'E' => {
            let slot = row.byte();
            let address = row.text();
            let text = row.text();
            let reference = row.byte();
            let validity = row.integer();
            let report = row.byte() != 0;
            let count = row.byte() as usize;
            let options =
                codec::SmsOptions::new((validity != u32::MAX).then_some(validity), report);
            let result = options.and_then(|o| codec::encode(address, text, reference, o));
            if count == 0 {
                assert!(matches!(result, Err(Error::InvalidArgs)));
            } else {
                let submission = result.unwrap();
                assert_eq!(submission.units().len(), count);
                for unit in submission.units() {
                    assert!(unit == row.blob());
                }
                if slot != 0 {
                    pipeline(
                        slot.try_into().unwrap(),
                        address,
                        text,
                        options.unwrap(),
                        submission.units(),
                        row,
                    );
                }
            }
        }
        b'D' => receive(row),
        b'X' => assert!(matches!(codec::decode(row.blob()), Err(Error::Protocol))),
        _ => panic!("invalid fixture tag"),
    }
}

fn main() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut buf = Vec::new();
    let mut n = 0;
    loop {
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let len = u32::from_le_bytes(size) as usize;
        if len == 0 {
            break;
        }
        assert!(len <= 1_000_000);
        buf.resize(len, 0);
        input.read_exact(&mut buf)?;
        let mut row = Fields(&buf);
        check(&mut row);
        assert!(row.0.is_empty());
        n += 1;
    }
    assert!(input.bytes().next().is_none());
    println!("{n}");
    Ok(())
}
