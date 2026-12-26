// SPDX-License-Identifier: GPL-2.0-or-later
//! Look at a table on the build host.
//!   carrier-table defaults
//!   carrier-table check FILE
//!   carrier-table show FILE NAME
//!   carrier-table select FILE     lines "home gid1 gid2 imsi name" on stdin
//!   carrier-table apn FILE        the same for a table of access points
use a22x_carrier_profile::{ApnMatch, ApnTable, Card, Match, Profile, Table};
use std::io::BufRead;

#[path = "../../native/mm-daemon/src/sha.rs"]
mod sha;

fn bytes(text: &str) -> Vec<u8> {
    let digits: Vec<_> = text.chars().filter_map(|c| c.to_digit(16)).collect();
    digits
        .chunks(2)
        .map(|c| (c[0] << 4 | c.get(1).unwrap_or(&15)) as u8)
        .collect()
}

fn cards(choose: impl Fn(&Card) -> String) -> Result<(), String> {
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        let part: Vec<&str> = line.splitn(5, ' ').collect();
        let [home, gid1, gid2, imsi, spn] = part[..] else {
            return Err("five words are needed".into());
        };
        let absent = |t| if t == "-" { "" } else { t };
        let card = Card {
            home,
            gid1: &bytes(absent(gid1)),
            gid2: &bytes(absent(gid2)),
            imsi: absent(imsi),
            spn: absent(spn),
        };
        println!("{}", choose(&card));
    }
    Ok(())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let table = |path: &str| {
        let raw = std::fs::read(path).map_err(|e| e.to_string())?;
        Table::parse(&raw, sha::digest).map_err(|e| format!("refused: {e}"))
    };
    let print = |profile: &Profile| {
        for (name, value) in profile.values() {
            println!("{name}={value}");
        }
    };
    match args[..] {
        ["defaults"] => {
            println!("base {}", a22x_carrier_profile::base(sha::digest));
            print(&Profile::default());
        }
        ["check", path] => println!("{} profiles", table(path)?.names().len()),
        ["show", path, name] => print(&table(path)?.named(name).ok_or("no such profile")?),
        ["select", path] => {
            let table = table(path)?;
            cards(|card| {
                let found = table.select(card);
                match found.kind {
                    Match::Row => found.name.into(),
                    kind => format!("{kind:?}"),
                }
            })?;
        }
        ["apn", path] => {
            let raw = std::fs::read(path).map_err(|e| e.to_string())?;
            let table = ApnTable::parse(&raw, sha::digest).map_err(|e| format!("refused: {e}"))?;
            cards(|card| match table.select(card) {
                ApnMatch::Row {
                    internet, messages, ..
                } => format!(
                    "{} {}",
                    internet.map_or("-", |i| &i.name),
                    messages.map_or("-", |m| &m.name)
                ),
                other => format!("{other:?}"),
            })?;
        }
        _ => return Err("defaults | check FILE | show FILE NAME | select FILE | apn FILE".into()),
    }
    Ok(())
}
