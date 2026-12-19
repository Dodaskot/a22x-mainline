// SPDX-License-Identifier: GPL-2.0-or-later
//! The first program of BOOT is a shell script of the base image. Let it do
//! at the same time what does not depend on each other: unpacking the modem
//! files takes 2 s, and the fixed second after the USB gadget is not needed.
use super::{Result, need};

const USB: [&str; 2] = [
    "\techo \"$udc\" > $g/UDC\n\tsleep 1\n",
    "\techo \"$udc\" > $g/UDC\n\tfor i in $(seq 50); do [ -e /sys/class/net/usb0 ] && break; sleep 0.02; done\n",
];
const DISK: [&str; 2] = [
    "for i in 1 2 3 4 5; do [ -e /dev/mmcblk0 ] && break; sleep 1; done\n",
    "for i in $(seq 100); do [ -e /dev/mmcblk0 ] && break; sleep 0.05; done\n",
];
const START: &str = "mkdir -p /dev/pts && mount -t devpts devpts /dev/pts\n";
const CHECK: &str = "\t\t\tif [ -d /newroot/run ] && [ ! -L /newroot/run ] &&\n\t\t\t   echo \"";
const UNPACK: &str = "  /a22x-runtime.cpio.xz\" | sha256sum -c - >/dev/null &&
\t\t\t   mount -t tmpfs -o mode=0755,nosuid,nodev tmpfs /newroot/run; then
\t\t\t\t( set -o pipefail
\t\t\t\t  cd /newroot/run && mkdir -m 0700 .a22x-stage &&
\t\t\t\t  cd .a22x-stage && { xzcat /a22x-runtime.cpio.xz | cpio -idmu; } &&
\t\t\t\t  test -s run/a22x/native-r.platform &&
\t\t\t\t  mv run/a22x ../a22x &&
\t\t\t\t  mv run/systemd ../systemd
\t\t\t\t) || msg \"A22x runtime unpack failed, units unavailable\"
\t\t\telse
\t\t\t\tmsg \"A22x runtime integrity or tmpfs failure\"
\t\t\tfi
";

/// Every replaced part must be present exactly once, or nothing is built.
pub fn faster(script: &str, archive_sha: &str) -> Result<String> {
    let old = format!("{CHECK}{archive_sha}{UNPACK}");
    for part in [USB[0], DISK[0], START, &old] {
        need(script.matches(part).count() == 1, "init-part")?;
    }
    let early = format!(
        "{START}
# The modem files for the new root's /run, beside everything below.
unpack() {{
\techo \"{archive_sha}  /a22x-runtime.cpio.xz\" | sha256sum -c - >/dev/null || return 1
\tmkdir -p /a22x-run && mount -t tmpfs -o mode=0755,nosuid,nodev tmpfs /a22x-run || return 1
\t( set -o pipefail
\t  cd /a22x-run && mkdir -m 0700 .a22x-stage &&
\t  cd .a22x-stage && {{ xzcat /a22x-runtime.cpio.xz | cpio -idmu; }} &&
\t  test -s run/a22x/native-r.platform &&
\t  mv run/a22x ../a22x &&
\t  mv run/systemd ../systemd
\t)
}}
unpack 2>/dev/null &
unpacking=$!
"
    );
    let late = "\t\t\t# Never start a partially extracted stack.
\t\t\tif [ -d /newroot/run ] && [ ! -L /newroot/run ] && wait $unpacking; then
\t\t\t\tmount --move /a22x-run /newroot/run || msg \"A22x runtime not moved, units unavailable\"
\t\t\telse
\t\t\t\tmsg \"A22x runtime integrity, tmpfs or unpack failure, units unavailable\"
\t\t\tfi
";
    Ok(script
        .replacen(&old, late, 1)
        .replacen(START, &early, 1)
        .replacen(USB[0], USB[1], 1)
        .replacen(DISK[0], DISK[1], 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(sha: &str) -> String {
        format!(
            "#!/bin/sh\n{START}{}{}{CHECK}{sha}{UNPACK}exec switch_root\n",
            DISK[0], USB[0]
        )
    }

    #[test]
    fn the_unpacking_starts_first_and_is_awaited_before_the_switch() {
        let sha = "ab".repeat(32);
        let new = faster(&script(&sha), &sha).unwrap();
        let at = |text: &str| new.find(text).unwrap_or_else(|| panic!("{text}"));
        assert!(at("unpack 2>/dev/null &\n") < at("/dev/mmcblk0"));
        assert!(at("wait $unpacking") > at("/sys/class/net/usb0"));
        assert!(at("wait $unpacking") < at("exec switch_root"));
        assert_eq!(new.matches(&sha).count(), 1);
        assert_eq!(new.matches("native-r.platform").count(), 1);
        assert!(!new.contains("sleep 1;") && !new.contains("sleep 1\n"));
        for tool in ["sh", "dash", "bash"] {
            use std::io::Write;
            let Ok(mut shell) = std::process::Command::new(tool)
                .arg("-n")
                .stdin(std::process::Stdio::piped())
                .spawn()
            else {
                continue;
            };
            shell
                .stdin
                .take()
                .unwrap()
                .write_all(new.as_bytes())
                .unwrap();
            assert!(shell.wait().unwrap().success(), "{tool}");
        }
    }

    /// The real script of an image, for a run in a private mount namespace.
    #[test]
    #[ignore = "needs A22X_INIT, A22X_INIT_SHA and A22X_INIT_OUT"]
    fn rewrites_the_script_of_a_real_image() {
        let var = |name| std::env::var(name).unwrap();
        let script = std::fs::read_to_string(var("A22X_INIT")).unwrap();
        let new = faster(&script, &var("A22X_INIT_SHA")).unwrap();
        std::fs::write(var("A22X_INIT_OUT"), new).unwrap();
    }

    #[test]
    fn an_unknown_script_is_refused() {
        let sha = "ab".repeat(32);
        assert!(faster(&script(&sha), &"cd".repeat(32)).is_err());
        assert!(faster(&script(&sha).replace("sleep 1\n", "sleep 2\n"), &sha).is_err());
        let twice = script(&sha).repeat(2);
        assert!(faster(&twice, &sha).is_err());
    }
}
