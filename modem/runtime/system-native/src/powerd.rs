// SPDX-License-Identifier: GPL-2.0-or-later
//! The sleep settings of BOOT: t2-powerd's configuration and the power key.
//!
//! Nothing here touches /etc or /usr (W08). `powerd-conf` runs before each
//! start of t2-powerd and leaves the file the daemon is given with `-c`:
//! the user's own /etc/t2-powerd.conf when there is one, else the settings
//! below. `power-key` makes logind leave a short press of the power key to
//! the shell and read the change without a restart.
use crate::{Result, files::Files};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

/// What t2-powerd is started with (`-c`).
pub const CONF: &str = "/run/a22x/etc/t2-powerd.conf";
/// The user's own file; it wins when it exists.
const USER_CONF: &str = "/etc/t2-powerd.conf";
/// The hooks as the unit binds them in t2-powerd's own name space.
const HOOKS: &str = "/etc/t2-powerd/hooks";

const LOGIND_DROP_IN: &str = "/run/systemd/logind.conf.d/50-a22x-power-key.conf";
/// logind finds /run/systemd/logind.conf.d before /usr/lib and after /etc.
const LOGIND_TEXT: &str = "# A22x BOOT: a short press belongs to the shell, a long one switches off.\n\
[Login]\nHandlePowerKey=ignore\nHandlePowerKeyLongPress=poweroff\n";

/// The built-in settings. Phosh handles the power key, the modem daemon
/// holds a logind inhibitor during a call, and no wakeup source is ignored.
fn builtin() -> String {
    format!(
        "# Built into the A22x BOOT; write /etc/t2-powerd.conf to use your own.\n\
suspend_delay = 10\n\
connector = DSI-1\n\
inhibit_on_ssh = yes\n\
inhibit_on_usb_host = yes\n\
inhibit_on_nbd_root = no\n\
power_key = no\n\
dbus_modem = no\n\
wake_grace_modem_quiet = 5\n\
maintenance =\n\
gpu_boost = no\n\
battery = no\n\
hooks_dir = {HOOKS}\n"
    )
}

/// One file in one piece, so that a start never reads half of it.
pub(crate) fn replace(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let part = dir.join(format!(".{}.part", path.file_name().unwrap().to_string_lossy()));
    let mut file = fs::File::create(&part)?;
    file.write_all(data)?;
    file.set_permissions(fs::Permissions::from_mode(0o644))?;
    file.sync_all()?;
    fs::rename(&part, path)
}

pub fn conf(files: &Files) -> Result<()> {
    let user = files.path(USER_CONF);
    let data = match fs::read(&user) {
        Ok(data) if user.is_file() => {
            eprintln!("a22x-system: t2-powerd uses {USER_CONF}");
            data
        }
        _ => builtin().into_bytes(),
    };
    replace(&files.path(CONF), &data).map_err(|e| format!("t2-powerd configuration: {e}"))
}

pub fn power_key(files: &Files) -> Result<()> {
    power_key_with(files, reload_logind)
}

fn power_key_with(files: &Files, reload: impl Fn() -> bool) -> Result<()> {
    replace(&files.path(LOGIND_DROP_IN), LOGIND_TEXT.as_bytes())
        .map_err(|e| format!("power key: {e}"))?;
    // A logind that is not running yet reads the drop-in when it starts.
    if !reload() {
        eprintln!("a22x-system: logind is not running, it reads the power key setting at start");
    }
    Ok(())
}

pub const RELOAD: [&str; 4] = ["kill", "--kill-whom=main", "--signal=HUP", "systemd-logind.service"];

/// SIGHUP makes logind read its configuration again, sessions stay.
fn reload_logind() -> bool {
    Command::new("systemctl")
        .args(RELOAD)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::Tree;
    use std::cell::Cell;

    fn conf_of(tree: &Tree) -> String {
        fs::read_to_string(tree.files().path(CONF)).unwrap()
    }

    #[test]
    fn built_in_settings_are_those_of_the_phone() {
        let tree = Tree::new();
        conf(&tree.files()).unwrap();
        let text = conf_of(&tree);
        let lines: Vec<_> = text.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(
            lines,
            [
                "suspend_delay = 10",
                "connector = DSI-1",
                "inhibit_on_ssh = yes",
                "inhibit_on_usb_host = yes",
                "inhibit_on_nbd_root = no",
                "power_key = no",
                "dbus_modem = no",
                "wake_grace_modem_quiet = 5",
                "maintenance =",
                "gpu_boost = no",
                "battery = no",
                "hooks_dir = /etc/t2-powerd/hooks",
            ]
        );
        assert!(!text.contains("ignore_wakeup_sources"));
        let mode = fs::metadata(tree.files().path(CONF)).unwrap().mode_bits();
        assert_eq!(mode, 0o644);
    }

    trait Bits {
        fn mode_bits(&self) -> u32;
    }
    impl Bits for fs::Metadata {
        fn mode_bits(&self) -> u32 {
            self.permissions().mode() & 0o777
        }
    }

    #[test]
    fn the_users_own_file_wins_and_is_not_changed() {
        let tree = Tree::new();
        tree.add("/etc/t2-powerd.conf", "suspend_delay = 99\n");
        conf(&tree.files()).unwrap();
        assert_eq!(conf_of(&tree), "suspend_delay = 99\n");
        assert_eq!(
            fs::read_to_string(tree.files().path(USER_CONF)).unwrap(),
            "suspend_delay = 99\n"
        );
    }

    #[test]
    fn a_removed_user_file_gives_the_built_in_settings_at_the_next_start() {
        let tree = Tree::new();
        tree.add("/etc/t2-powerd.conf", "suspend_delay = 99\n");
        conf(&tree.files()).unwrap();
        fs::remove_file(tree.files().path(USER_CONF)).unwrap();
        conf(&tree.files()).unwrap();
        assert!(conf_of(&tree).contains("suspend_delay = 10\n"));
    }

    #[test]
    fn a_directory_in_place_of_the_user_file_is_not_a_choice() {
        let tree = Tree::new();
        fs::create_dir_all(tree.files().path(USER_CONF)).unwrap();
        conf(&tree.files()).unwrap();
        assert!(conf_of(&tree).contains("suspend_delay = 10\n"));
    }

    #[test]
    fn power_key_drop_in_is_written_and_logind_is_signalled_once() {
        let tree = Tree::new();
        let calls = Cell::new(0);
        power_key_with(&tree.files(), || {
            calls.set(calls.get() + 1);
            true
        })
        .unwrap();
        power_key_with(&tree.files(), || {
            calls.set(calls.get() + 1);
            false
        })
        .unwrap();
        assert_eq!(calls.get(), 2);
        let text = fs::read_to_string(tree.files().path(LOGIND_DROP_IN)).unwrap();
        assert!(text.contains("\n[Login]\nHandlePowerKey=ignore\nHandlePowerKeyLongPress=poweroff\n"));
        assert!(LOGIND_DROP_IN.starts_with("/run/systemd/logind.conf.d/50-"));
    }

    #[test]
    fn reload_is_a_hangup_to_the_main_process_only() {
        assert_eq!(
            RELOAD,
            ["kill", "--kill-whom=main", "--signal=HUP", "systemd-logind.service"]
        );
    }
}
