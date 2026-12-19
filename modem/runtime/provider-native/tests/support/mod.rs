// SPDX-License-Identifier: GPL-2.0-or-later
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::process::Command;

pub fn private_command() -> (Command, String) {
    let name = format!(
        "a22x-provider-{}-{}",
        std::env::consts::ARCH,
        std::process::id()
    );
    let path = std::env::temp_dir().join(&name);
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let config = path.join("isolated.conf");
    let address = format!("unix:abstract=/{name}");
    fs::write(
        &config,
        format!(
            r#"<busconfig>
      <listen>{address}</listen>
      <type>session</type><auth>EXTERNAL</auth>
      <policy context="default">
        <allow user="*"/><allow own="*"/>
        <allow send_destination="*"/><allow receive_sender="*"/>
      </policy>
    </busconfig>"#
        ),
    )
    .unwrap();
    let mut child = Command::new("/usr/bin/dbus-daemon");
    child.env_clear().args([
        &format!("--config-file={}", config.display()),
        "--nofork",
        "--print-address=1",
        "--nopidfile",
    ]);
    (child, address)
}
