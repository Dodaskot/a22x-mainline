//! Run each synthetic shared-reader operation with the same registration owner
//! as the USSI differential tests and an independent detached voice table.
mod common;
use a22x_ims_ussi::{wire::Mode, Dialogs, Ended, Error, LateVoice};
use common::Fake;
use std::fmt::Write as _;
use std::path::PathBuf;

const NOW: u64 = 1_000;

fn hex(value: &str) -> String {
    let mut result = String::new();
    for byte in value.bytes() {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

fn text(input: &str) -> String {
    String::from_utf8(
        (0..input.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&input[i..i + 2], 16).unwrap())
            .collect(),
    )
    .unwrap()
}

struct Voice {
    owner: u64,
    cid: String,
    until_ms: u64,
    fail: bool,
    result: Option<String>,
}
impl LateVoice for Voice {
    type Owner = u64;
    type Dialog = ();
    fn current(&self) -> u64 {
        1
    }
    fn ended(&self, call_id: &str) -> Option<Ended<u64, ()>> {
        (self.owner != 0 && call_id == self.cid).then_some(Ended {
            owner: self.owner,
            dialog: (),
            until_ms: self.until_ms,
        })
    }
    fn deliver(&mut self, (): (), message: &str) -> Result<(), Error> {
        assert!(self.result.is_none());
        self.result = Some(message.to_owned());
        if self.fail {
            Err(Error::Unavailable)
        } else {
            Ok(())
        }
    }
}

fn reference(name: &str) -> String {
    if let Some(dir) = std::env::var_os("USSI_READER_TRACES") {
        return std::fs::read_to_string(PathBuf::from(dir).join(format!("{name}.tsv"))).unwrap();
    }
    let root = std::env::var("USSI_REFERENCE")
        .unwrap_or_else(|_| "../modem-userspace/root-usr/lib/a22x/lib".to_owned());
    let output = std::process::Command::new("python3")
        .args(["-I", "-B", "tests/oracle.py", &root, name, "reader"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn run(name: &str) {
    let mut state = Dialogs::new();
    let mut io = Fake::default();
    let mut actual = String::new();
    let mut reads = 0;
    for (index, line) in reference(name).lines().enumerate() {
        let row: Vec<_> = line.split('\t').collect();
        assert_eq!(row.len(), 5);
        let mut effects = vec![];
        let mut result = "-".to_owned();
        io.unavailable = false;
        match row[0] {
            "new" => state = Dialogs::new(),
            "control" => state.control(NOW, true, false, &[text(row[1])], &mut io),
            "registered" => state.registered(row[1].parse().unwrap(), Some(Mode::Online), &mut io),
            "read" => {
                let args: Vec<_> = row[1].split(',').collect();
                let n = |i: usize| args[i].parse::<u64>().unwrap();
                let mut voice = Voice {
                    owner: n(1),
                    cid: text(args[5]),
                    until_ms: n(2),
                    fail: n(4) == 1,
                    result: None,
                };
                io.unavailable = n(3) == 0;
                let read = |timeout: u64| {
                    reads += 1;
                    effects.push(format!("wait={}", hex(&timeout.to_string())));
                    let message = (args[7] != "-").then(|| text(args[7]));
                    if message.as_deref() == Some("!") {
                        Err(Error::Unavailable)
                    } else {
                        Ok((NOW, message))
                    }
                };
                result = match state.read(n(0), n(6), read, &mut voice, &mut io) {
                    Ok(Some(item)) => format!("text-{}", hex(&item)),
                    Ok(None) => "-".into(),
                    Err(Error::Unavailable) => "error".into(),
                    _ => panic!("unexpected reader outcome"),
                };
                if let Some(message) = voice.result {
                    effects.push(format!("late={}", hex(&message)));
                }
            }
            _ => panic!("unknown action"),
        }
        effects.extend(
            io.output
                .drain(..)
                .map(|(kind, data)| format!("{kind}={}", hex(&data))),
        );
        let events = if effects.is_empty() {
            "-".into()
        } else {
            effects.join(",")
        };
        let deadline = state
            .deadline_ms()
            .map_or_else(|| "-".into(), |d| d.to_string());
        let rust = format!("{}\t{}\t{result}\t{deadline}\t{events}", row[0], row[1]);
        writeln!(actual, "{rust}").unwrap();
        assert_eq!(rust, line, "{name} operation {}", index + 1);
    }
    assert_eq!(reads, 33);
    if let Some(dir) = std::env::var_os("USSI_READER_RESULTS") {
        std::fs::write(PathBuf::from(dir).join(format!("{name}.tsv")), actual).unwrap();
    }
    eprintln!("{name} matched 38 reader actions and 33 ordered reads");
}

#[test]
fn first_source() {
    run("a22x-volte")
}
#[test]
fn second_source() {
    run("a22x-volte2")
}

#[test]
fn unrelated_item_keeps_its_own_metadata_without_a_copy() {
    struct Item {
        value: String,
        age: u64,
    }
    impl AsRef<str> for Item {
        fn as_ref(&self) -> &str {
            &self.value
        }
    }
    let item = Item {
        value: "NOTIFY synthetic".into(),
        age: 17,
    };
    let address = item.value.as_ptr();
    let mut voice = Voice {
        owner: 0,
        cid: String::new(),
        until_ms: 0,
        fail: false,
        result: None,
    };
    let mut io = Fake::default();
    let returned = Dialogs::new()
        .read(1, 0, |_| Ok((NOW, Some(item))), &mut voice, &mut io)
        .unwrap()
        .unwrap();
    assert_eq!(address, returned.value.as_ptr());
    assert_eq!(returned.age, 17);
    assert!(io.output.is_empty());
}
