//! Replay the same host-generated synthetic cases on either CPU. The library
//! and its consumers never invoke Python or read test fixtures.
use a22x_ims_core::*;
use std::fmt::Write as _;

fn bytes(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
fn flag(b: bool) -> &'static str {
    if b {
        "True"
    } else {
        "False"
    }
}

fn fixtures() -> String {
    if let Some(path) = std::env::var_os("A22X_CORE_CASES") {
        return std::fs::read_to_string(path).unwrap();
    }
    let output = std::process::Command::new("python3")
        .args(["-I", "-B", "tests/oracle.py"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("local host Python is required for the source comparison");
    assert!(
        output.status.success(),
        "oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn both_ims_sources() {
    let text = fixtures();
    let mut actual = String::new();
    let mut count = 0;
    for line in text.lines() {
        let (op, fields) = line.split_once('\t').unwrap();
        let fields: Vec<_> = fields
            .split('\t')
            .map(|s| String::from_utf8(bytes(s)).unwrap())
            .collect();
        let (expected, args) = fields.split_last().unwrap();
        let arg = &args[0];
        let value: String = match op {
            "status" => status(arg).to_string(),
            "matches_response" => flag(matches_response(arg, &args[1])).into(),
            "subscription_packet" => flag(subscription_packet(arg)).into(),
            "registration_aor" => registration_aor(arg).unwrap_or("None").into(),
            "contact" => contact(arg, args[1].parse().unwrap(), args[2].parse().unwrap()).unwrap(),
            "registered_fields" => {
                let metadata = RegisterMetadata {
                    domain: "ims.invalid",
                    local: "2001:db8::1".parse().unwrap(),
                    via_port: 5062,
                    contact: &args[1],
                    call_id: "synthetic",
                    sequence: 4,
                    branch: 4,
                    expires: 7200,
                }
                .render()
                .unwrap();
                let result = registered_fields(&metadata, arg).unwrap();
                std::iter::once(result.identity)
                    .chain(result.routes)
                    .collect::<Vec<_>>()
                    .join("\0")
            }
            "binding_lifetime" => binding_lifetime(arg, &args[1], args[2].parse().unwrap())
                .map_or_else(|_| "ERROR".into(), |v| v.to_string()),
            "mmtel_echo" => format!("{:?}", mmtel_echo(arg, &args[1])).to_ascii_lowercase(),
            "proxies" => advertised_proxies(arg)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
            "pani" => pani_from_network_info(&bytes(arg)).unwrap_or_default(),
            "voice" => {
                let profile = std::array::from_fn(|i| args[i].parse().unwrap());
                let p = voice_policy("00101", Some(profile));
                format!(
                    "{},{},{},{},{},{}",
                    p.client,
                    p.server,
                    p.ringing,
                    p.ringback,
                    p.subscription,
                    flag(p.from_profile)
                )
            }
            "stream" => SipRecords::new()
                .feed(arg.as_bytes())
                .map_or_else(|_| "ERROR".into(), |v| v.join("\0")),
            _ => panic!("unknown test"),
        };
        count += 1;
        let (inputs, _) = line.rsplit_once('\t').unwrap();
        write!(actual, "{inputs}\t").unwrap();
        for byte in value.bytes() {
            write!(actual, "{byte:02x}").unwrap();
        }
        actual.push('\n');
        assert_eq!(&value, expected, "synthetic case {count} in {op}");
    }
    assert_eq!(count, 244);
    if let Some(path) = std::env::var_os("A22X_CORE_RESULTS") {
        std::fs::write(path, actual).unwrap();
    }
    println!("offline Python comparison passed {count} synthetic examples across both lanes");
}
