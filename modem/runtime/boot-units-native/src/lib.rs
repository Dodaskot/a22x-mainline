// SPDX-License-Identifier: GPL-2.0-or-later
//! One explicit .12 to R1 transition for the systemd subtree of a newc map.
//! This library never opens paths, follows links, starts jobs or writes images.
#![forbid(unsafe_code)]

use a22x_admission_native::{sha256, R1_MM_UNIT};
use a22x_bootformat_native::{valid_path, Entries, Entry};
use a22x_layout_native::{CONDITION, CONDITIONAL, DROPIN};
use std::collections::BTreeMap;

const ROOT: &str = "run/systemd/system/";
const OFONO: &str = "a22x-ofono.service";
const CONN: &str = "a22x-conn.service.d/90-e4bt-selection.conf";
const MODEM: &str = "a22x-modem.service";
const MODEM_SELECTION: &str = "a22x-modem.service.d/90-e4bt-selection.conf";
const IMS: &str = "a22x-ims-net.service";
const MM: &str = "a22x-modemd.service";
const OLD_MM_UNIT: &str = "c856d605b3065e2092df14bfe721938163734453259738f6abfeb47845e5fe9f";
const SELECT: &str = "a22x-select.service";
const SYSTEM: &str = "/run/a22x/libexec/a22x-system";
const SLEEP: &str = "a22x-sleep.service";
const POWER_KEY: &str = "a22x-power-key.service";
/// t2-powerd's settings: `a22x-system powerd-conf` leaves them here before
/// each start, from the user's /etc/t2-powerd.conf or the built-in ones.
const POWERD: &str = "/run/a22x/bin/t2-powerd";
const POWERD_CONF: &str = "/run/a22x/etc/t2-powerd.conf";
const FILE: u32 = 0o100644;
const LINK: u32 = 0o120777;
const DIR: u32 = 0o040755;

// Public .12 units.txt ce27ea02, layout.tsv 00003393 and powerd.unit
// 1aecd712. The seals cover names, file types, modes, lengths, bodies,
// Wants and Requires link bytes and directories. See verify for framing.
const BASE: &str = "3eab5dd874e3ea6b5ca86dd2652f88f2e6efc2c37690a1fa86f879eb28e5751e";
const R1: &str = "53663aaf87ecc92ef2c80ef6eb21815415b48da164e50f03cf0b90c7ba4180a1";
/// The same units with OLD_MM_UNIT, as in the images before r8.0.
const OLD_R1: &str = "9694d084fc7e19b7b6a1005be774a09f9dd29c4e4b271b851d17a3ea2d44770a";
const COUNT: usize = 71;
const SHARED_STATE: &str = "a22x-shared-state.service";
const SHARED_CHOICES: &str = "a22x-shared-choices.service";
const SHARED_CHOICES_PATH: &str = "a22x-shared-choices.path";
const REMOVE: [&str; 4] = [
    "a22x-ofono-native.service",
    "a22x-ofono.service.d/00-a22x-boot-layout.conf",
    "a22x-ofono.service.d",
    "multi-user.target.wants/a22x-ofono.service",
];

type Result<T> = std::result::Result<T, &'static str>;
type View<'a> = BTreeMap<&'a str, &'a Entry>;

fn digest(data: Vec<u8>) -> String {
    sha256(data).iter().map(|b| format!("{b:02x}")).collect()
}

fn view(tree: &Entries) -> Result<View<'_>> {
    let parent = tree.get("run/systemd/system").ok_or("units-directory")?;
    if parent.mode != DIR || !parent.data.is_empty() {
        return Err("units-directory");
    }
    let mut units = View::new();
    for (name, entry) in tree.range(ROOT.to_owned()..) {
        let Some(key) = name.strip_prefix(ROOT) else {
            break;
        };
        if units.len() >= COUNT
            || key.len() > 128
            || !valid_path(key)
            || !key.is_ascii()
            || entry.data.len() > 2048
        {
            return Err("units-layout");
        }
        units.insert(key, entry);
    }
    Ok(units)
}

fn script_reference(bytes: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(bytes) else {
        return true;
    };
    let text = s.to_ascii_lowercase();
    text.contains('\0')
        || [
            "python",
            ".py",
            "girepository",
            "pygobject",
            "gobject-introspection",
        ]
        .iter()
        .any(|marker| text.contains(marker))
        || text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == "gi")
}

/// A command line that still goes through a shell or a script file.
fn shell(bytes: &[u8]) -> bool {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| line.starts_with("Exec"))
        .flat_map(|line| line.split(|c: char| c == '=' || c.is_whitespace()))
        .any(|word| word.ends_with(".sh") || word.ends_with("/sh"))
}

fn verify(units: &View<'_>, native: bool) -> Result<()> {
    // All keys are relative to ROOT, ordered by bytes. Prefix each record
    // with three big-endian u32 values, followed by its name and body.
    let mut record = b"A22x R1 units v1\0".to_vec();
    for (&name, &entry) in units {
        if native && (script_reference(&entry.data) || shell(&entry.data)) {
            return Err("units-interpreter");
        }
        for word in [entry.mode, name.len() as u32, entry.data.len() as u32] {
            record.extend_from_slice(&word.to_be_bytes());
        }
        record.extend_from_slice(name.as_bytes());
        record.extend_from_slice(&entry.data);
    }
    if native {
        if units.len() != COUNT || ![R1, OLD_R1].contains(&digest(record).as_str()) {
            return Err("units-r1");
        }
    } else if units.len() != 59 || digest(record) != BASE {
        return Err("units-source");
    }
    Ok(())
}

// The source seal fixes each directive and occurrence. An empty ExecStart=
// is a systemd reset and must survive the connection selector rewrite.
fn rewrite(source: &View<'_>, name: &str, changes: &[(&str, &str)]) -> Result<Entry> {
    let input = source.get(name).ok_or("units-missing")?;
    let text = std::str::from_utf8(&input.data).map_err(|_| "units-text")?;
    let mut output = String::with_capacity(text.len());
    for line in text.lines() {
        let updated = changes
            .iter()
            .find(|(field, _)| line.starts_with(field) && line.len() > field.len())
            .map_or(line, |(_, new)| *new);
        if !updated.is_empty() || line.is_empty() {
            output.push_str(updated);
            output.push('\n');
        }
    }
    Ok(Entry::new(FILE, output.into_bytes()))
}

fn edits(source: &View<'_>, mm: &[u8]) -> Result<Entries> {
    // The programs of an image know one unit each: those before r8.0 the first,
    // later ones that with its own stop limit. The caller has to match them.
    let known = [(725, OLD_MM_UNIT), (744, R1_MM_UNIT)];
    if !known.contains(&(mm.len(), digest(mm.to_vec()).as_str())) {
        return Err("units-mm-pin");
    }
    let mut changes = Entries::new();
    changes.insert(MM.into(), Entry::new(FILE, mm));
    for unit in CONDITIONAL {
        if unit != OFONO {
            changes.insert(format!("{unit}.d/{CONDITION}"), Entry::new(FILE, DROPIN));
        }
    }
    for (name, data) in [
        (
            OFONO,
            include_bytes!("../../portable/units/a22x-ofono-r1.service.in").as_slice(),
        ),
        (
            "a22x-ofono-prepare.service",
            include_bytes!("../../portable/units/a22x-ofono-prepare-r1.service.in").as_slice(),
        ),
        (
            "a22x-ofono-start.service",
            include_bytes!("../../portable/units/a22x-ofono-start-r1.service.in").as_slice(),
        ),
    ] {
        changes.insert(name.into(), Entry::new(FILE, data));
    }
    // The small jobs of BOOT, one program instead of a script each.
    let start = |job: &str| format!("ExecStart={SYSTEM} {job}");
    let sram = format!(
        "{}\nExecStop={SYSTEM} restart-marker leave",
        start("restart-marker normal")
    );
    let hooks = format!(
        "Environment=A22X_RUNTIME=/run/a22x\n{}",
        ["pre-suspend", "post-resume"]
            .map(|hook| format!("BindReadOnlyPaths={SYSTEM}:/etc/t2-powerd/hooks/{hook}:norbind"))
            .join("\n")
    );
    for (name, rows) in [
        (
            // The check finds the partition itself, without waiting for udev.
            "a22x-binding.service",
            &[
                (
                    "Description=",
                    "Description=Check that this phone is an SM-A226B".into(),
                ),
                ("Requires=", String::new()),
                ("After=", "After=local-fs.target".into()),
                ("ExecStart=", start("device-check")),
            ][..],
        ),
        (
            "a22x-charger-mode.service",
            &[
                ("ExecStart=", start("charger start")),
                ("ExecStop=", format!("ExecStop={SYSTEM} charger stop")),
            ],
        ),
        (
            "a22x-deep-sleep.service",
            &[("ExecStart=", start("sleep boot"))],
        ),
        (
            "a22x-sram.service",
            &[
                (
                    "Before=",
                    "Conflicts=shutdown.target\nBefore=sysinit.target shutdown.target".into(),
                ),
                ("ExecStart=", sram),
            ],
        ),
        (
            "a22x-usbnet.service",
            &[("ExecStart=", start("usb-network"))],
        ),
        (
            "t2-powerd.service",
            &[
                ("Environment=", hooks),
                (
                    "ExecStart=",
                    format!(
                        "ExecStartPre=-{SYSTEM} powerd-conf\nExecStart={POWERD} -c {POWERD_CONF} -f"
                    ),
                ),
            ],
        ),
        // Replaced as a whole by the connectivity selection drop-in.
        (
            // Wi-Fi is the last driver of the shared power controller, and the
            // modem cannot start before it.
            "a22x-conn.service",
            &[
                (
                    "Before=",
                    "DefaultDependencies=no\nConflicts=shutdown.target\nBefore=NetworkManager.service shutdown.target".into(),
                ),
                (
                    "After=",
                    "After=a22x-binding.service systemd-modules-load.service local-fs.target".into(),
                ),
                (
                    "ExecStart=",
                    "ExecStart=/run/a22x/conn/a22x-conn-select start".into(),
                ),
            ],
        ),
    ] {
        let rows: Vec<_> = rows.iter().map(|(k, v)| (*k, v.as_str())).collect();
        changes.insert(name.into(), rewrite(source, name, &rows)?);
    }
    changes.insert(
        SLEEP.into(),
        Entry::new(
            FILE,
            include_bytes!("../../portable/units/a22x-sleep-r1.service.in").as_slice(),
        ),
    );
    // W09: one modem state for every system the Recovery keeps. The shared
    // place is bound over /var/lib/a22x-modem before any modem service, and
    // the user's choices in /etc/a22x follow it both ways.
    changes.insert(
        SHARED_STATE.into(),
        Entry::new(
            FILE,
            format!(
                "[Unit]\nDescription=A22x modem state shared by every system on this phone\n\
DefaultDependencies=no\nConditionPathIsDirectory=/.a22x-systems\n\
After=local-fs.target\n\
Before=sysinit.target a22x-binding.service a22x-modem.service a22x-provision.service a22x-select.service\n\
Conflicts=shutdown.target\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\n\
ExecStart={SYSTEM} shared-state prepare\n"
            )
            .into_bytes(),
        ),
    );
    changes.insert(
        SHARED_CHOICES_PATH.into(),
        Entry::new(
            FILE,
            b"[Unit]\nDescription=A22x modem choices back to the shared place\n\
ConditionPathIsDirectory=/.a22x-systems/shared/modem\n\n\
[Path]\nPathChanged=/etc/a22x\nUnit=a22x-shared-choices.service\n"
                .to_vec(),
        ),
    );
    changes.insert(
        SHARED_CHOICES.into(),
        Entry::new(
            FILE,
            format!(
                "[Unit]\nDescription=A22x modem choices back to the shared place\n\
ConditionPathIsDirectory=/.a22x-systems/shared/modem\n\n\
[Service]\nType=oneshot\nExecStart={SYSTEM} shared-state save\n"
            )
            .into_bytes(),
        ),
    );
    // The power key belongs to the shell; logind is told before it starts,
    // or by a hangup when it already runs. Nothing is written to /etc.
    changes.insert(
        POWER_KEY.into(),
        Entry::new(
            FILE,
            format!(
                "[Unit]\nDescription=A22x power key: a short press to the shell, a long one switches off\n\
DefaultDependencies=no\nAfter=local-fs.target\n\
Before=systemd-logind.service sysinit.target shutdown.target\nConflicts=shutdown.target\n\n\
[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart={SYSTEM} power-key\n"
            )
            .into_bytes(),
        ),
    );
    changes.insert("sysinit.target.wants".into(), Entry::empty(DIR));
    changes.insert("sleep.target.wants".into(), Entry::empty(DIR));
    changes.insert("a22x-ofono.service.requires".into(), Entry::empty(DIR));
    for (dir, unit) in [
        ("sleep.target.wants", SLEEP),
        ("multi-user.target.wants", "a22x-ofono-start.service"),
        ("sysinit.target.wants", SHARED_STATE),
        ("sysinit.target.wants", POWER_KEY),
        ("multi-user.target.wants", SHARED_CHOICES_PATH),
        ("a22x-ofono.service.requires", "a22x-ofono-prepare.service"),
    ] {
        changes.insert(
            format!("{dir}/{unit}"),
            Entry::new(LINK, format!("../{unit}").into_bytes()),
        );
    }
    // The distribution's own ModemManager and oFono stay installed (their
    // packages bring the bus rules, polkit actions and mmcli) but never run
    // beside this stack: a runtime mask, as `systemctl mask --runtime` makes,
    // for the duration of this BOOT only. Nothing in /etc is touched.
    // An enabled ModemManager's alias in /etc then names a masked unit.
    for unit in ["ModemManager.service"] {
        changes.insert(unit.into(), Entry::new(LINK, b"/dev/null".to_vec()));
    }
    // R1 preselection uses GetUnit before the adapter gets any start job.
    // Reference the fragment for ordering only. RemainAfterExit keeps the
    // selector loaded, while only the post-MM gate requests the adapter.
    changes.insert(
        SELECT.into(),
        rewrite(
            source,
            SELECT,
            &[
                ("Before=", "Before=a22x-ofono.service"),
                (
                    "ExecStart=",
                    "ExecStart=/run/a22x/libexec/a22x-runtime select",
                ),
            ],
        )?,
    );
    for (name, action) in [
        ("a22x-provision.service", "prepare"),
        ("a22x-sim2-kick.service", "sim2-kick"),
        ("a22x-uapi.service", "check-module"),
    ] {
        let exec = format!("ExecStart=/run/a22x/libexec/a22x-runtime {action}");
        changes.insert(
            name.into(),
            rewrite(source, name, &[("ExecStart=", &exec)])?,
        );
    }
    changes.insert(
        CONN.into(),
        rewrite(
            source,
            CONN,
            &[
                (
                    "ExecStart=",
                    "ExecStart=/run/a22x/conn/a22x-conn-select start",
                ),
                (
                    "ExecStartPost=",
                    "ExecStartPost=/run/a22x/conn/a22x-conn-select post",
                ),
            ],
        )?,
    );
    changes.insert(
        MODEM.into(),
        rewrite(
            source,
            MODEM,
            // The modem belongs to this BOOT and starts beside the rest of the
            // system. Only its service above needs the selected userspace.
            &[
                (
                    "Requires=",
                    "DefaultDependencies=no\nConflicts=shutdown.target\nRequires=a22x-binding.service\nWants=sys-kernel-debug.mount",
                ),
                (
                    // The kernel module's state is read from debugfs; nothing
                    // else in this unit mounts it.
                    "After=",
                    "After=a22x-binding.service local-fs.target systemd-modules-load.service a22x-sram.service sys-kernel-debug.mount",
                ),
                (
                    "Before=",
                    "Before=a22x-modemd.service NetworkManager.service shutdown.target",
                ),
                (
                    "ExecStart=",
                    "ExecStart=/run/a22x/lib/a22x-modem/a22x-modem\nExecStartPost=-/run/a22x/libexec/a22x-system firewall",
                ),
                (
                    "ExecStop=",
                    "ExecStop=/run/a22x/lib/a22x-modem/a22x-modem stop\nExecStopPost=-/run/a22x/lib/a22x-modem/a22x-modem settle",
                ),
                ("Restart=", "Restart=no\nLimitCORE=0"),
                (
                    // The modules for the running kernel, named as uname -r
                    // names it (W07); %v is that release.
                    "AssertPathExists=",
                    "AssertPathExists=/run/a22x/lib/a22x-modem/%v/runtime.ko",
                ),
            ],
        )?,
    );
    changes.insert(
        MODEM_SELECTION.into(),
        rewrite(
            source,
            MODEM_SELECTION,
            // The launcher kept beside the modules for the running kernel
            // (%v), bound over its common name; the directory is named as
            // uname -r names the kernel (W07).
            &[(
                "BindReadOnlyPaths=",
                "BindReadOnlyPaths=-/run/a22x/lib/a22x-modem/%v/%v/a22x-modem:/run/a22x/lib/a22x-modem/a22x-modem:norbind",
            )],
        )?,
    );
    changes.insert(
        IMS.into(),
        rewrite(
            source,
            IMS,
            &[
                ("Environment=", "Environment=A22X_RUNTIME=/run/a22x"),
                ("ExecStart=", "ExecStart=/run/a22x/libexec/a22x-ims-net"),
                ("Restart=", "Restart=no"),
                ("RestartSec=", ""),
            ],
        )?,
    );
    Ok(changes)
}

/// Accept only the public .12 layout and the reviewed MM unit. Reject a
/// partial or repeated transition. Every error leaves the entire tree intact.
pub fn replace(tree: &mut Entries, mm: &[u8]) -> Result<()> {
    let mut projected = view(tree)?;
    verify(&projected, false)?;
    let changes = edits(&projected, mm)?;
    for name in REMOVE {
        projected.remove(name).ok_or("units-missing")?;
    }
    for (name, entry) in &changes {
        projected.insert(name, entry);
    }
    verify(&projected, true)?;
    // No fallible checks after this point. Only the changed entries are
    // owned here, including no copy of unrelated ramdisk payloads.
    for name in REMOVE {
        tree.remove(&format!("{ROOT}{name}"));
    }
    for (name, entry) in changes {
        tree.insert(format!("{ROOT}{name}"), entry);
    }
    Ok(())
}

/// Verify the complete native layout without modifying or activating it.
pub fn validate(tree: &Entries) -> Result<()> {
    verify(&view(tree)?, true)
}

#[cfg(test)]
mod tests;
