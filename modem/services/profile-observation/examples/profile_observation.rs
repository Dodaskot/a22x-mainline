// SPDX-License-Identifier: MIT
//! A line protocol for synthetic, in-memory tests only.
use a22x_profile_observation::{project, Health, Records, Result, Unavailable};
use std::io::{self, BufRead};
use std::sync::atomic::{AtomicUsize, Ordering};

fn health(result: Result<Health>) -> String {
    result.map_or_else(
        |_| "-".to_owned(),
        |h| {
            format!(
                "{},{},{},{},{}",
                h.t_first, h.blocked, h.error, h.stop, h.finished
            )
        },
    )
}

fn probe(request: &str) -> String {
    let mut fields = request.split(' ');
    let op = fields.next().unwrap();
    let action = fields.next().unwrap();
    let name = fields.next().unwrap();
    let limit = fields.next().unwrap().parse::<usize>().unwrap();
    let data = fields.next().unwrap();
    assert_eq!(data.len() % 2, 0);
    let bytes: Vec<_> = data
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect();
    if op == "P" {
        return health(project(&bytes));
    }
    let records = Records::from_verified_source();
    let calls = AtomicUsize::new(0);
    if action == "closed" {
        records.close();
        records.close();
    }
    let run = || {
        let fetch = |actual_name: &'static str, actual_limit: usize| {
            assert_eq!((actual_name, actual_limit), (name, limit));
            calls.fetch_add(1, Ordering::Relaxed);
            match action {
                "lost" => return Err(Unavailable),
                "during" => records.close(),
                "nested" => assert_eq!(
                    records.read("home_v1", 513, |_, _| panic!("nested callback")),
                    Err(Unavailable)
                ),
                "normal" => (),
                _ => panic!("invalid source access"),
            }
            Ok(bytes.as_slice())
        };
        match op {
            "H" => health(records.health(fetch)),
            "R" => records.read(name, limit, fetch).map_or_else(
                |_| "-".to_owned(),
                |v| {
                    assert_eq!(v, bytes);
                    "same".to_owned()
                },
            ),
            _ => panic!("unsupported operation"),
        }
    };
    let value = if action == "wrong" {
        std::thread::scope(|s| s.spawn(run).join().unwrap())
    } else {
        run()
    };
    let closed = records.closed();
    let follow = records
        .read("home_v1", 513, |name, limit| {
            assert_eq!((name, limit), ("home_v1", 513));
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(b"ok\n")
        })
        .is_ok();
    format!(
        "{} {} {} {} {}",
        value,
        u8::from(closed),
        calls.load(Ordering::Relaxed),
        u8::from(follow),
        u8::from(records.closed())
    )
}

fn main() {
    for line in io::stdin().lock().lines() {
        println!("{}", probe(&line.unwrap()));
    }
}
