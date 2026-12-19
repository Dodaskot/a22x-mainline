use a22x_ims_media::{Audio, Mode};
use std::process::Command;

fn decode(token: &str) -> String {
    if token == "-" {
        return String::new();
    }
    String::from_utf8(
        (0..token.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&token[at..at + 2], 16).unwrap())
            .collect(),
    )
    .unwrap()
}

fn run(slot: &str) {
    let reference = Command::new("python3")
        .args(["-I", "-B", "tests/audio_oracle.py", slot])
        .output()
        .expect("offline audio reference");
    assert!(
        reference.status.success(),
        "{}",
        String::from_utf8_lossy(&reference.stderr)
    );
    let cases: Vec<Vec<_>> = String::from_utf8(reference.stdout)
        .unwrap()
        .lines()
        .map(|line| line.split_ascii_whitespace().map(decode).collect())
        .collect();
    let base = Audio::parse(&cases[0][0]).unwrap();
    let mut accepted = 0;
    for (i, fields) in cases.iter().enumerate() {
        let result = Audio::parse(&fields[0]);
        assert_eq!(result.is_ok(), fields.len() > 1, "slot {slot} input {i}");
        let Ok(a) = result else { continue };
        accepted += 1;
        assert_eq!(a.body.as_ptr(), fields[0].as_ptr());
        let mut actual = vec![
            a.endpoint.0.to_string(),
            a.endpoint.1.to_string(),
            a.mode.as_str().into(),
            a.version.to_string(),
        ];
        actual.extend(a.identity.map(str::to_owned));
        actual.push(a.codec.0.into());
        actual.push(a.codec.1.clone());
        actual.push(
            a.mappings()
                .iter()
                .map(|(pt, map)| format!("{pt}={map}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
        for test in [
            base.offered(&a),
            a.offered(&base),
            base.precedes(&a),
            a.precedes(&base),
            base.same_stream(&a),
        ] {
            actual.push(u8::from(test).to_string());
        }
        for mode in [Mode::Duplex, Mode::Inactive, Mode::Send, Mode::Receive] {
            assert!(a.describe(mode, a.version).is_err());
            actual.push(
                a.version
                    .checked_add(1)
                    .map(|v| a.describe(mode, v).unwrap())
                    .unwrap_or_default(),
            );
        }
        assert_eq!(actual, fields[1..], "input {i}");
    }
    assert!(accepted > 25 && cases.len() - accepted > 45);
    println!(
        "SIM {slot} audio {} cases, {} accepted, {} rejected",
        cases.len(),
        accepted,
        cases.len() - accepted
    );
}

#[test]
fn first_slot() {
    run("1")
}

#[test]
fn second_slot() {
    run("2")
}

#[test]
fn group_offer_and_codec_selector_agree_on_bare_cr() {
    let body = concat!(
        "v=0\r\no=- 1 1 IN IP6 2001:db8::1\r\nc=IN IP6 2001:db8::1\r\n",
        "m=audio 4800 RTP/AVP 000\ra=x-note:extra 111\n",
        "a=rtpmap:000 AMR/8000\n",
    );
    let audio = Audio::parse(body).unwrap();
    assert_eq!(audio.codec.0, "000");
    assert_eq!(audio.mappings().len(), 1);
}

#[test]
fn direction_is_exact() {
    for mode in [Mode::Duplex, Mode::Inactive, Mode::Send, Mode::Receive] {
        assert_eq!(Mode::try_from(mode.as_str()), Ok(mode));
    }
    for value in ["", "SENDRECV", "hold", "sendonly\r\n"] {
        assert!(Mode::try_from(value).is_err());
    }
}
