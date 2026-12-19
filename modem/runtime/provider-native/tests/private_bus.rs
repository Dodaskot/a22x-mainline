// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_provider_native::*;
use dbus::blocking::Connection;
use std::{
    io::{BufRead, BufReader},
    process::{Child, Stdio},
};
mod support;
struct Isolated(Child);
impl Drop for Isolated {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[derive(Default)]
struct Absent(Vec<String>);
impl Units for Absent {
    fn run(&mut self, q: Show<'_>) -> Result<Output> {
        assert_eq!(q.names().len(), 1);
        self.0.push(q.names()[0].into());
        Ok(Output {
            success: true,
            stdout: b"LoadState=not-found\nActiveState=inactive\nFragmentPath=\nDropInPaths=\n"
                .to_vec(),
        })
    }
}
#[test]
fn isolated_name_list_ownership_and_driver_pid() {
    let (mut command, address) = support::private_command();
    let mut bus = Isolated(
        command
            .stdout(Stdio::piped())
            .stdin(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let endpoint = BufReader::new(bus.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(endpoint.split(',').next(), Some(&*address));
    let caller = Connection::new_address(&endpoint).unwrap();
    let mut client = &caller;
    let claimant = Connection::new_address(&endpoint).unwrap();
    let mut stock = |provider| {
        Ok(StockFiles {
            activation: None,
            primary: String::new(),
            alias: (provider == Provider::Mm).then(|| Alias::Mask(String::new())),
        })
    };
    let mut units = Absent::default();
    let synthetic = std::env::temp_dir().join("unopened-synthetic-root");
    assert_eq!(client.pid_of(DBUS).unwrap(), bus.0.id());
    assert!(client.pid_of(SYSTEMD).is_err());
    assert!(client.pid_of(MM).is_err());
    assert!(!client.name_has_owner(Provider::Mm).unwrap());
    assert!(!client.name_has_owner(Provider::Ofono).unwrap());
    check_names(&mut client, &mut units, &mut stock, &synthetic, 0, true).unwrap();
    assert_eq!(
        units.0,
        [Provider::Mm.unit(), MM_ALIAS, Provider::Ofono.unit()]
    );
    units.0.clear();
    claimant.request_name(OFONO, false, false, true).unwrap();
    check_names(&mut client, &mut units, &mut stock, &synthetic, 0, false).unwrap();
    assert_eq!(units.0, [Provider::Mm.unit(), MM_ALIAS]);
    assert_eq!(
        check_names(&mut client, &mut units, &mut stock, &synthetic, 0, true)
            .unwrap_err()
            .reason(),
        "occupied-org.ofono"
    );
    claimant.request_name(MM, false, false, true).unwrap();
    let count = units.0.len();
    assert_eq!(
        check_names(&mut client, &mut units, &mut stock, &synthetic, 0, true)
            .unwrap_err()
            .reason(),
        "occupied-org.freedesktop.ModemManager1"
    );
    assert_eq!(count, units.0.len());
    assert!(client.name_has_owner(Provider::Mm).unwrap());
    assert!(client.name_has_owner(Provider::Ofono).unwrap());
}
