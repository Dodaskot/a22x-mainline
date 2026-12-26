//! R1 admits a single paired release. The independent catalogue lives
//! outside the selected tree. Nothing here reads mutable user preferences,
//! chooses another source, launches helpers or reopens the package.
use super::{
    component, digest, field, record, require, version, Fail, Profile, Result, ENTRY, MAX_ELF,
};
use a22x_release_pins::{self as pins, Record, Source};
use std::fmt::Write;
use std::os::unix::fs::MetadataExt;

const HELPERS: [&str; 7] = [
    "bin/a22x-sim",
    "lib/a22x-modem/a22x-callaudio",
    "lib/a22x-modem/a22x-notify",
    "lib/a22x-modem/a22x-sim2-kick",
    "lib/a22x-modem/a22x-voice",
    "libexec/a22x-hfp/a22x-hfp-bridge",
    "libexec/a22x-hfp/hfp-select",
];
const REQUIRES: &str = concat!(
    r#"{"arch":"aarch64","board":"samsung,a22x","commands":["amixer","aplay","arecord","ip","pw-dump","pw-record","sha256sum","systemd-inhibit","xtables-nft-multi"],"#,
    r#""dbus":"libdbus-1.so.3","glibc_min":"2.39","libraries":["ld-linux-aarch64.so.1","libasound.so.2","libc.so.6","libdbus-1.so.3","libgcc_s.so.1","libm.so.6","libpipewire-0.3.so.0","libsamplerate.so.0"],"#,
    r#""mode":"native-r","optional_services":["NetworkManager.service","bluetooth.service"],"services":["dbus.service"],"state":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","user_services":["pipewire.service","wireplumber.service"]}"#,
);

fn executable(data: &[u8]) -> Result<()> {
    require(
        data.len() >= 64
            && data.starts_with(b"\x7fELF\x02\x01\x01")
            // EXEC or DYN: a statically linked musl program is EXEC (W10).
            && matches!(data[16..18], [2, 0] | [3, 0])
            && (data[18..20] == [183, 0]
                || (!cfg!(feature = "service") && data[18..20] == [62, 0])),
    )
}

fn receipt(raw: &[u8], r: Record<'_>) -> Result<()> {
    let source = r.source.as_str();
    let expected = format!(
        concat!(
            r#"{{"entry":"/run/a22x-selected/libexec/a22x-mm/a22x-modemd","fallback":"refuse","manifest_sha256":"{}","#,
            r#""mm_component":"a22x-mm-component-r1","mm_data_native":true,"mm_inbox_native":true,"mm_native_sha256":"{}","#,
            r#""mm_ofono_pair":true,"mode":"native-r","ofono":true,"ofono_component":"a22x-ofono-component-v1","ofono_native_sha256":"{}","#,
            r#""origin":"{}","reason":"{}-selected","root":"/run/a22x-selected","schema":"a22x-selection-r1","source":"{}","#,
            r#""state":"selected","state_schema":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","#,
            r#""userspace_schema":"a22x-userspace-r1","version":"{}"}}"#,
            "\n"
        ),
        r.manifest,
        r.mm,
        r.ofono,
        r.source.origin(),
        source,
        source,
        r.version
    );
    require(raw == expected.as_bytes())
}

fn adapter(raw: &[u8], image: &[u8]) -> Result<()> {
    let text = std::str::from_utf8(raw).map_err(|_| Fail::Policy)?;
    let source = field(text, r#""source_commit":""#)?;
    let lock = field(text, r#""cargo_lock_sha256":""#)?;
    require(
        pins::digest(lock)
            && source.len() == 40
            && source.bytes().any(|b| b != b'0')
            && source
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
    )?;
    let canonical = format!(
        concat!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
            r#""component":"a22x-ofono-native","entry":"a22x-ofono-owner","files":{{"a22x-ofono-owner":{}}},"#,
            r#""requires":{{"authority":"org.a22x.ModemAuthority1","authority_version":1,"explicit_selection":true,"manager":"org.freedesktop.ModemManager1","only_provider":"org.ofono"}},"#,
            r#""schema":"a22x-ofono-component-v1","selectable_by_userspace_v1":false,"source_commit":"{}","version":"0.1.7"}}"#,
            "\n"
        ),
        lock,
        record(image),
        source
    );
    require(raw == canonical.as_bytes())
}

impl Profile {
    fn verify_helpers(&mut self, base: &[u8], row: Record<'_>) -> Result<()> {
        let v = version(std::str::from_utf8(base).map_err(|_| Fail::Policy)?)?;
        require(v == row.version)?;
        let mut canonical = String::from(r#"{"files":{"#);
        let mut remaining = 16 << 20;
        for (i, key) in HELPERS.into_iter().enumerate() {
            let data = self.selected(key, 0o755, MAX_ELF.min(remaining))?;
            executable(&data)?;
            remaining -= data.len() as u64;
            if i != 0 {
                canonical.push(',');
            }
            write!(canonical, r#""{key}":{}"#, record(&data)).map_err(|_| Fail::Policy)?;
        }
        writeln!(
            canonical,
            r#"}},"requires":{REQUIRES},"schema":"a22x-userspace-r1","version":"{v}"}}"#
        )
        .map_err(|_| Fail::Policy)?;
        require(base == canonical.as_bytes())
    }

    pub(super) fn verify_release(&mut self, raw: &[u8], base: &[u8], desc: &[u8]) -> Result<()> {
        use super::super::paired::OWNER_ELF;
        // The BOOT release and the launch tools must stay under the same
        // directories for this epoch, including when a file inode survives
        // a directory rename. Sibling runtime entries may change normally.
        for dir in ["run/a22x", "run/a22x/libexec"] {
            let path = self.root.join(dir);
            self.parents(&path)?;
            let md = path.symlink_metadata().map_err(|_| Fail::Policy)?;
            require(
                md.is_dir()
                    && md.uid() == self.uid
                    && md.gid() == self.uid
                    && md.mode() & 0o6022 == 0,
            )?;
            self.mutable_dirs
                .push((path, md.dev(), md.ino(), md.mode(), md.gid()));
        }
        let catalog = self.checked(&pins::PATH[1..], 0o644, pins::MAX_BYTES as u64)?;
        let text = std::str::from_utf8(raw).map_err(|_| Fail::Policy)?;
        let source = Source::from_name(field(text, r#""source":""#)?).map_err(|_| Fail::Policy)?;
        let row = pins::parse(&catalog)
            .and_then(|records| records.select(source, &digest(base)))
            .map_err(|_| Fail::Policy)?;
        receipt(raw, row)?;
        self.verify_helpers(base, row)?;
        crate::stage("component");
        require(digest(desc) == row.mm)?;
        let mm = self.selected(ENTRY, 0o755, MAX_ELF)?;
        executable(&mm)?;
        require(digest(&mm) == row.mm_elf)?;
        component(desc, &mm)?;
        drop(mm);
        let peer = self.selected("libexec/a22x-ofono/component.json", 0o644, 4096)?;
        require(digest(&peer) == row.ofono)?;
        let owner = self.checked(&OWNER_ELF[1..], 0o755, MAX_ELF)?;
        executable(&owner)?;
        require(digest(&owner) == row.ofono_elf)?;
        adapter(&peer, &owner)?;
        drop(owner);
        for (file, sha) in [
            (pins::MANAGER_LAUNCH, row.mm_launch),
            (pins::ADAPTER_READY, row.ready),
        ] {
            let binary = self.checked(&file[1..], 0o755, MAX_ELF)?;
            executable(&binary)?;
            require(digest(&binary) == sha)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{bytes, MAX_ELF};
    use std::fs::{metadata, OpenOptions};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    #[test]
    fn a_program_may_have_exactly_the_size_limit() {
        let path = std::env::temp_dir().join(format!("a22x-elf-limit-{}", std::process::id()));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o700)
            .open(&path)
            .unwrap();
        let uid = metadata(&path).unwrap().uid();
        let read = || bytes(&path, uid, Some(0o700), MAX_ELF).map(|b| b.len() as u64);
        file.set_len(MAX_ELF).unwrap();
        assert!(read().is_ok_and(|n| n == 6 << 20));
        file.set_len(MAX_ELF + 1).unwrap();
        assert!(read().is_err());
        std::fs::remove_file(&path).unwrap();
    }
}
