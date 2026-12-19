//! Parse only the five sanitized n084 labels. Both slots must be
//! structurally sound even though the public collector reports SIM1.
use super::json::Value;

pub(super) const NAMES: [&str; 5] = [
    "sim-card-presence",
    "sim-card-status",
    "sim-uicc-file",
    "sim-atr",
    "service-continuity",
];
const CARDS: &[&str] = &[
    "NO_REPORT",
    "READY",
    "SIM_LOCK_REQUIRED",
    "INSIDE_PF_ERROR",
    "LOCK_SC",
    "PIN_REQUIRED",
    "PUK_REQUIRED",
    "CARD_BLOCKED",
    "LOCK_FD",
    "LOCK_PN",
    "LOCK_PU",
    "LOCK_PP",
    "LOCK_PC",
    "CARD_NOT_PRESENT",
    "CARD_ERROR",
];
const LIFECYCLE: &[&str] = &["INIT_COMPLETE", "PB_INIT_COMPLETE"];
const QUERY: &[&str] = &[
    "NOT_SENT",
    "PENDING",
    "RESET",
    "RX_GAP",
    "UNRECOGNIZED",
    "GENERIC_RESPONSE",
];
const UICC: &[&str] = &[
    "NOT_SENT",
    "APPS_PENDING",
    "USIM_APP",
    "FILE_PENDING",
    "FILE_READ",
    "GENERIC_RESPONSE",
    "FILE_STATUS",
    "UNSUPPORTED",
    "RESET",
    "NO_APPS",
    "RX_GAP",
];
const ATR: &[&str] = &[
    "NOT_SENT",
    "PENDING",
    "VALID",
    "GENERIC_RESPONSE",
    "INVALID",
    "RESET",
];

fn fields<'a, const N: usize>(line: &'a str, keys: [&str; N]) -> Option<[&'a str; N]> {
    let mut output = [""; N];
    let mut parts = line.split(' ');
    for (out, key) in output.iter_mut().zip(keys) {
        *out = parts.next()?.strip_prefix(key)?;
    }
    parts.next().is_none().then_some(output)
}
fn count(s: &str, n: usize, leading_zeroes: bool) -> Option<u32> {
    if s.is_empty()
        || s.len() > n
        || (!leading_zeroes && s.len() > 1 && s.starts_with('0'))
        || !s.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    s.parse().ok()
}
fn flag(s: &str) -> Option<bool> {
    match s {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

fn presence(line: &str, slot: &str) -> Option<Value> {
    let [id, card, identifier] = fields(line, ["", "card_type=", "identifier="])?;
    if id != slot
        || !matches!(card, "REPORTED" | "NO_REPORT")
        || !matches!(identifier, "READ" | "NO_REPORT")
    {
        return None;
    }
    Some(object!("card_type"=>card,"identifier"=>identifier))
}

fn status(line: &str, slot: &str) -> Option<Value> {
    let (main, query) = match line.split_once(" query=") {
        Some((main, q))
            if (CARDS.contains(&q) && q != "NO_REPORT")
                || LIFECYCLE.contains(&q)
                || QUERY.contains(&q) =>
        {
            (main, Value::from(q))
        }
        Some(_) => return None,
        None => (line, Value::Null),
    };
    let [id, state, events, latest] = fields(main, ["", "", "events=", "latest="])?;
    let events = count(events, 10, false)?;
    if id != slot
        || !CARDS.contains(&state)
        || (events == 0) != (latest == "NO_REPORT")
        || (!LIFECYCLE.contains(&latest) && latest != state)
    {
        return None;
    }
    Some(object!("card_status"=>state,"latest"=>latest,"events"=>u64::from(events),"query"=>query))
}

fn uicc(line: &str) -> Option<Value> {
    let [id, state, sent, reply, file_sent, file_reply, sw1, sw2, terminal, attempt] = fields(
        line,
        [
            "",
            "state=",
            "apps_sent=",
            "apps_reply=",
            "file_sent=",
            "file_reply=",
            "sw1=",
            "sw2=",
            "terminal=",
            "tx_attempted=",
        ],
    )?;
    let (sent, reply, file_sent, file_reply, terminal, attempt) = (
        flag(sent)?,
        flag(reply)?,
        flag(file_sent)?,
        flag(file_reply)?,
        flag(terminal)?,
        flag(attempt)?,
    );
    let (sw1, sw2) = (count(sw1, 3, true)?, count(sw2, 3, true)?);
    let direct = !sent && !reply && file_sent && attempt;
    if id != "SIM1"
        || !UICC.contains(&state)
        || sw1 > 255
        || sw2 > 255
        || (reply && !sent)
        || (file_sent && !reply && !direct)
        || (file_reply && !file_sent)
    {
        return None;
    }
    if state == "FILE_READ"
        && (sent != reply
            || (file_sent, file_reply, sw1, sw2, attempt) != (true, true, 144, 0, true))
    {
        return None;
    }
    Some(
        object!("result"=>state,"apps_sent"=>sent,"apps_reply"=>reply,"file_sent"=>file_sent,"file_reply"=>file_reply,"sw1"=>u64::from(sw1),"sw2"=>u64::from(sw2),"terminal"=>terminal),
    )
}
fn atr(line: &str) -> Option<Value> {
    let [id, state, size, convention, source] =
        fields(line, ["", "state=", "bytes=", "convention=", "source="])?;
    let size = count(size, 2, false)?;
    let valid = state == "VALID";
    if id != "SIM1"
        || !ATR.contains(&state)
        || !matches!(convention, "NONE" | "DIRECT" | "INVERSE")
        || !matches!(source, "NONE" | "LIVE" | "TERMINAL")
    {
        return None;
    }
    if valid {
        if !(2..=33).contains(&size) || convention == "NONE" || source == "NONE" {
            return None;
        }
    } else if size != 0 || convention != "NONE" {
        return None;
    }
    Some(
        object!("result"=>state,"valid"=>valid,"bytes"=>u64::from(size),"convention"=>convention,"source"=>source),
    )
}
fn runtime(line: &str) -> Option<Value> {
    let (mut enabled, mut finished, mut attempted, mut result) = (None, None, None, None);
    for token in line.split_ascii_whitespace() {
        let (key, value) = token.split_once('=')?;
        match key {
            "enabled" => enabled = Some(value),
            "finished" => finished = Some(value),
            "attempted" => attempted = Some(value),
            "result" => result = Some(value),
            _ => (),
        }
    }
    let raw = result?;
    let digits = raw.strip_prefix(['+', '-']).unwrap_or(raw);
    if enabled? != "1" || digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let finished = flag(finished?)?;
    let attempted = flag(attempted?)?;
    Some(Value::from(if finished {
        "ENDED"
    } else if attempted {
        "RUNNING"
    } else {
        "STARTING"
    }))
}

pub(super) fn parse(endpoint: &str, bytes: &[u8]) -> Option<Value> {
    if !bytes.is_ascii() {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?.strip_suffix('\n')?;
    match endpoint {
        "sim-card-presence" | "sim-card-status" => {
            let parse = if endpoint == "sim-card-presence" {
                presence
            } else {
                status
            };
            let (one, two) = text.split_once('\n')?;
            let first = parse(one, "SIM1")?;
            parse(two, "SIM2")?;
            Some(first)
        }
        "sim-uicc-file" => uicc(text),
        "sim-atr" => atr(text),
        "service-continuity" => runtime(text),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn both_rows_required() {
        let id = "SIM1 card_type=REPORTED identifier=READ\n";
        let peer = "SIM2 card_type=NO_REPORT identifier=NO_REPORT\n";
        assert!(parse(NAMES[0], format!("{id}{peer}").as_bytes()).is_some());
        for rows in [
            id.to_owned(),
            format!("{peer}{id}"),
            format!("{id}{peer}\n"),
            format!("{id}{id}"),
        ] {
            assert!(parse(NAMES[0], rows.as_bytes()).is_none());
        }
    }
    #[test]
    fn no_file_success_without_confirmation() {
        let good="SIM1 state=FILE_READ apps_sent=0 apps_reply=0 file_sent=1 file_reply=1 sw1=144 sw2=0 terminal=1 tx_attempted=1\n";
        assert!(parse(NAMES[2], good.as_bytes()).is_some());
        for (k, v) in [
            ("144", "143"),
            ("attempted=1", "attempted=0"),
            ("file_reply=1", "file_reply=0"),
            ("SIM1", "SIM2"),
        ] {
            assert!(parse(NAMES[2], good.replace(k, v).as_bytes()).is_none());
        }
    }
}
