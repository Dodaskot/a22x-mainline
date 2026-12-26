//! Fixed data-plane inputs from the selected root. The tests supply a
//! private replica. No absolute link is ever followed into the host root.
use super::*;
use a22x_data_files as files;
use a22x_link_io as links;
use std::fs::File;

#[cfg(not(feature = "service"))]
const DEBUG: &str = "n084";
#[cfg(feature = "service")]
const DEBUG: &str = "sys/kernel/debug/a22x_sms";
const CATALOGUES: &str = "usr/share/mobile-broadband-provider-info";
const INDEX: &str = "run/a22x-selected/lib/a22x-volte/media-stock.json";
const OTHER_INDEX: &str = "run/a22x-selected/lib/a22x-volte2/media-stock.json";
const CLASS: &str = "sys/class/net/a22x0";
const INTERFACE: &str = "sys/devices/virtual/net/a22x0";
const CLASS_TARGET: &str = "../../devices/virtual/net/a22x0";
const MODE: &str = "proc/sys/net/ipv6/conf/a22x0/addr_gen_mode";
// Where the tool lives differs between systems: /usr/sbin is its own
// directory on Debian and a link to bin on Arch and Fedora. The first place
// that holds the real file is used; no link is followed to get there.
// No `ip` is needed: the link's addr_gen_mode is written directly (Mobian
// has no iproute2, 2026-12-19).
const XT: [&str; 2] = ["usr/sbin/xtables-nft-multi", "usr/bin/xtables-nft-multi"];

#[cfg(feature = "service")]
pub(super) use interface::InterfacePins;

#[cfg(feature = "service")]
mod interface {
    use super::*;
    use std::cell::{Cell, OnceCell};

    const CONF: &str = "proc/sys/net/ipv6/conf/a22x0";
    const ALIAS: &str = "sys/devices/virtual/net/a22x0/ifalias";
    const IFINDEX: &str = "sys/devices/virtual/net/a22x0/ifindex";

    // Keep an inert descriptor even for a partially published link. An
    // unlinked inode must not be recycled as the original object. sysctl
    // contents and the timestamps of their parents can change normally.
    /// open(2) itself with O_PATH|O_NOFOLLOW. Through std::fs a static musl
    /// build got ELOOP for the a22x0 class link; open(2) with the same flags
    /// works on both C libraries (W10).
    #[allow(unsafe_code)]
    fn open_path(path: &std::path::Path) -> Result<File> {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| Fail::Policy)?;
        // SAFETY: name is a valid C string for the duration of the call.
        let fd = unsafe {
            libc::open(
                name.as_ptr(),
                libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        require(fd >= 0)?;
        // SAFETY: fd is a new descriptor that nothing else owns.
        Ok(unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(fd) })
    }

    #[derive(PartialEq, Eq)]
    struct Identity(u64, u64, u32, u32, u32);
    fn identity(md: &Metadata) -> Identity {
        Identity(md.dev(), md.ino(), md.uid(), md.gid(), md.mode())
    }

    #[derive(Default)]
    struct Pin(OnceCell<(File, Identity)>);

    impl Pin {
        fn probe(&self, p: &Profile, name: &str) -> Result<Option<Metadata>> {
            let path = p.root.join(name);
            p.parents(&path)?;
            let md = match path.symlink_metadata() {
                Ok(md) => md,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) && self.0.get().is_none() => {
                    p.parents(&path)?;
                    return Ok(None);
                }
                Err(_) => return Err(Fail::Policy),
            };
            require(md.uid() == p.uid && md.nlink() != 0)?;
            let id = identity(&md);
            if let Some((_, known)) = self.0.get() {
                require(*known == id)?;
            } else {
                let handle = open_path(&path)?;
                require(identity(&handle.metadata().map_err(|_| Fail::Policy)?) == id)?;
                self.0.set((handle, id)).map_err(|_| Fail::Policy)?;
            }
            Ok(Some(md))
        }

        fn directory(&self, p: &Profile, name: &str) -> Result<Option<Metadata>> {
            let md = self.probe(p, name)?;
            if let Some(m) = &md {
                require(m.is_dir() && m.gid() == p.uid && m.mode() & 0o6022 == 0)?;
            }
            Ok(md)
        }

        fn attribute(&self, p: &Profile, name: &str, dir: &Metadata) -> Result<bool> {
            let Some(md) = self.probe(p, name)? else {
                return Ok(false);
            };
            require(
                md.is_file() && md.dev() == dir.dev() && md.nlink() == 1 && md.mode() & 0o7133 == 0,
            )?;
            Ok(true)
        }

        fn verify(&self, file: &File) -> Result<()> {
            let md = file.metadata().map_err(|_| Fail::Policy)?;
            require(self.0.get().is_some_and(|(_, id)| identity(&md) == *id))
        }
    }

    #[derive(Default)]
    pub(in super::super) struct InterfacePins {
        class: Pin,
        iface: Pin,
        alias: Pin,
        index: Pin,
        conf: Pin,
        mode: Pin,
        complete: OnceCell<Stamp>,
        issued: OnceCell<()>,
        failed: Cell<bool>,
    }

    impl InterfacePins {
        pub(in super::super) fn confirm(&self, p: &Profile) -> Result<()> {
            require(!self.failed.replace(true))?;
            // Check every present component even if another is missing.
            let class = self.class.probe(p, CLASS)?;
            if let Some(md) = &class {
                p.check_link(&p.root.join(CLASS), md, CLASS_TARGET)?;
            }
            let iface = self.iface.directory(p, INTERFACE)?;
            // Link::sample brackets the alias with ifindex. Both must
            // exist before committing the directory stamp and handing it
            // off. The actual values are read only by their consumers.
            let attributes = if let Some(dir) = &iface {
                let alias = self.alias.attribute(p, ALIAS, dir)?;
                let index = self.index.attribute(p, IFINDEX, dir)?;
                alias && index
            } else {
                false
            };
            let mut mode = false;
            if self.conf.directory(p, CONF)?.is_some() {
                if let Some(md) = self.mode.probe(p, MODE)? {
                    require(md.is_file() && md.nlink() == 1 && md.mode() & 0o6022 == 0)?;
                    mode = true;
                }
            }
            if class.is_some() && attributes && mode {
                // Creation of a field can change its parent's ctime. Once
                // complete, keep the same strict sysfs stamp as at boot.
                let current = mark(iface.as_ref().ok_or(Fail::Policy)?);
                require(*self.complete.get_or_init(|| current) == current)?;
            }
            self.failed.set(false);
            Ok(())
        }

        pub(super) fn take_ready(&self) -> Result<bool> {
            if self.complete.get().is_none() {
                return Ok(false);
            }
            self.issued.set(()).map_err(|_| Fail::Policy)?;
            Ok(true)
        }

        /// The data side starts again and opens the same interface anew.
        pub(super) fn ready_again(&self) -> bool {
            self.issued.get().is_some()
        }

        pub(super) fn verify(&self, iface: &File, mode: &File) -> Result<()> {
            self.iface.verify(iface)?;
            self.mode.verify(mode)
        }
    }
}

impl Profile {
    #[cfg(all(test, feature = "service", not(feature = "guest")))]
    pub(crate) fn wait_for_link(&mut self) {
        use std::os::unix::fs::DirBuilderExt;
        for name in [CLASS, INTERFACE, "proc/sys/net/ipv6/conf/a22x0"] {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(self.root.join(name).parent().unwrap())
                .unwrap();
        }
        self.interface = Some(Default::default());
    }

    /// Both documents belong to the same sealed admission, even though
    /// only the first one supplies the shared data index. Never open the
    /// other slot's contents as a substitute for missing metadata.
    pub(super) fn media_indices(&self) -> Result<[Stamp; 2]> {
        let seal = |name: &str| -> Result<Stamp> {
            let path = self.root.join(name);
            let mut entries = self.tracked.iter().filter(|(p, _)| p == &path);
            let id = entries.next().ok_or(Fail::Policy)?.1;
            require(entries.next().is_none() && stamp(&path)? == id)?;
            Ok(id)
        };
        let a = seal(INDEX)?;
        let b = seal(OTHER_INDEX)?;
        require((a.0, a.1) != (b.0, b.1))?;
        Ok([a, b])
    }

    fn check_link(&self, path: &Path, md: &Metadata, expected: &str) -> Result<()> {
        require(
            md.file_type().is_symlink()
                && md.uid() == self.uid
                && md.nlink() == 1
                && path.read_link().map_err(|_| Fail::Policy)?.as_os_str() == expected
                && stamp(path)? == mark(md),
        )
    }

    #[cfg(not(feature = "service"))]
    fn pin_link(&mut self, name: &str, expected: &str) -> Result<()> {
        let path = self.root.join(name);
        self.parents(&path)?;
        let md = path.symlink_metadata().map_err(|_| Fail::Policy)?;
        self.check_link(&path, &md, expected)?;
        self.tracked.push((path, mark(&md)));
        Ok(())
    }

    /// The package manager is free to update its binaries between launches,
    /// and each system keeps them in its own place. The tool is the first
    /// candidate that is a real file below real directories; how the names
    /// `iptables` and `ip6tables` resolve on the system does not matter,
    /// because the program is started from this very file.
    fn tool(&self, names: &[&'static str]) -> Result<&'static str> {
        for name in names {
            let path = self.root.join(name);
            if self.parents(&path).is_ok() && path.symlink_metadata().is_ok_and(|md| md.is_file()) {
                return Ok(name);
            }
        }
        Err(Fail::Policy)
    }
    pub(super) fn pin_data(&mut self) -> Result<()> {
        #[cfg(not(feature = "service"))]
        self.pin_link(CLASS, CLASS_TARGET)?;
        crate::stage("data-inputs xtables");
        // No candidate at all: the distribution's package is not installed.
        {
            let name = self.tool(&XT).map_err(|_| Fail::Layout)?;
            crate::stage(name);
            let bin = self.program(name, false).map_err(|e| {
                self.settled(e, name, |md| {
                    md.is_file() && md.nlink() == 1 && md.mode() & 0o7777 == 0o755
                })
            })?;
            self.tracked.push((
                self.root.join(name),
                mark(&bin.metadata().map_err(|_| Fail::Policy)?),
            ));
        }
        for name in [
            CATALOGUES,
            "etc/a22x",
            "run",
            DEBUG,
            #[cfg(feature = "service")]
            "sys/class/net",
            #[cfg(feature = "service")]
            "sys/devices/virtual/net",
            #[cfg(feature = "service")]
            "proc/sys/net/ipv6/conf",
        ] {
            // Each input names itself in the failure line.
            crate::stage(name);
            let input = self.data_input(name, true).map_err(|e| {
                // The distribution's catalogue; the rest is the kernel's or ours.
                if name == CATALOGUES {
                    self.settled(e, name, |md| md.is_dir() && md.mode() & 0o6022 == 0)
                } else {
                    e
                }
            })?;
            let md = input.metadata().map_err(|_| Fail::Policy)?;
            self.mutable_dirs.push((
                self.root.join(name),
                md.dev(),
                md.ino(),
                md.mode(),
                md.gid(),
            ));
        }
        #[cfg(feature = "service")]
        {
            crate::stage("data-inputs interface");
            require(self.interface.is_none())?;
            let pins = InterfacePins::default();
            pins.confirm(self)?;
            self.interface = Some(pins);
        }
        #[cfg(not(feature = "service"))]
        {
            let dev = self.data_input(INTERFACE, true)?;
            self.tracked.push((
                self.root.join(INTERFACE),
                mark(&dev.metadata().map_err(|_| Fail::Policy)?),
            ));
        }
        Ok(())
    }

    /// A refused distribution input that is absent, below a foreign
    /// directory, or of a foreign owner, type or mode, as a second look
    /// finds it, stays so until an administrator or a package acts. An input
    /// that changed while it was read is no such fact and keeps `fail`.
    fn settled(&self, fail: Fail, name: &str, shape: impl Fn(&Metadata) -> bool) -> Fail {
        let path = self.root.join(name);
        let settled = self.parents(&path).is_err()
            || match path.symlink_metadata() {
                Ok(md) => md.uid() != self.uid || !shape(&md),
                Err(e) => e.kind() == std::io::ErrorKind::NotFound,
            };
        if settled {
            Fail::Layout
        } else {
            fail
        }
    }

    fn data_input(&self, name: &str, dir: bool) -> Result<File> {
        let path = self.root.join(name);
        self.parents(&path)?;
        let before = stamp(&path)?;
        let fd = OpenOptions::new()
            .read(true)
            .custom_flags(
                libc::O_NONBLOCK
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | if dir { libc::O_DIRECTORY } else { 0 },
            )
            .open(&path)
            .map_err(|_| Fail::Policy)?;
        let md = fd.metadata().map_err(|_| Fail::Policy)?;
        require(
            md.uid() == self.uid
                && md.mode() & 0o6022 == 0
                && if dir {
                    md.is_dir()
                } else {
                    md.is_file() && md.nlink() == 1
                },
        )?;
        require(before == mark(&md) && before == stamp(&path)?)?;
        Ok(fd)
    }

    #[cfg(not(feature = "service"))]
    pub fn fixture_markers(&self) -> Result<File> {
        self.confirm()?;
        self.data_input("run", true)
    }

    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn radio_markers(&self) -> Result<File> {
        require(self.paired && self.writer_lock.is_some())?;
        self.confirm()?;
        let run = self.data_input("run", true)?;
        // Link this handle to the directory pinned before bus acquisition.
        let md = run.metadata().map_err(|_| Fail::Policy)?;
        let pinned = (
            self.root.join("run"),
            md.dev(),
            md.ino(),
            md.mode(),
            md.gid(),
        );
        require(self.mutable_dirs.contains(&pinned))?;
        self.confirm()?;
        Ok(run)
    }

    #[cfg(not(feature = "service"))]
    pub fn fixture_mms(&self) -> Result<Option<File>> {
        const NAME: &str = "run/mms-link.v1";
        self.confirm()?;
        match self.root.join(NAME).symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Ok(md) if md.mode() & 0o7777 == 0o600 => self.data_input(NAME, false).map(Some),
            _ => Err(Fail::Policy),
        }
    }

    pub fn home_root(&self) -> std::io::Result<File> {
        self.data_input(DEBUG, true).map_err(std::io::Error::other)
    }

    /// Only the selected service may wait for a late a22x0. Its first
    /// complete observation is binding for the lifetime of this Profile.
    pub(crate) fn data_link(&self) -> Result<Option<(File, links::Link)>> {
        self.confirm()?;
        #[cfg(feature = "service")]
        require(self.paired && self.writer_lock.is_some())?;
        #[cfg(feature = "service")]
        let pins = self.interface.as_ref().ok_or(Fail::Policy)?;
        #[cfg(feature = "service")]
        if !pins.take_ready()? {
            return Ok(None);
        }
        self.open_link()
    }

    fn open_link(&self) -> Result<Option<(File, links::Link)>> {
        #[cfg(feature = "service")]
        let pins = self.interface.as_ref().ok_or(Fail::Policy)?;
        let iface = self.data_input(INTERFACE, true)?;
        let mode = self.data_input(MODE, false)?;
        #[cfg(feature = "service")]
        pins.verify(&iface, &mode)?;
        let directory = iface.try_clone().map_err(|_| Fail::Policy)?;
        let null = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open("/dev/null")
            .map_err(|_| Fail::Policy)?;
        crate::stage("data-link");
        let link = links::Link::open(links::Config {
            iface,
            addr_gen_mode: mode,
            iptables: self.program(self.tool(&XT)?, true)?,
            ip6tables: self.program(self.tool(&XT)?, true)?,
            null,
        })
        .map_err(|_| Fail::Policy)?;
        self.confirm()?;
        Ok(Some((directory, link)))
    }

    pub fn data(&self) -> Result<crate::data::Controller> {
        let (interface, link) = self.data_link()?.unzip();
        crate::stage("data-registry");
        let io = self.data_files(interface)?;
        crate::stage("data-profiles");
        Ok(crate::data::Controller::new(
            io,
            link,
            self.data_profiles()?,
        ))
    }

    /// Everything of the data side anew, for a start after an error in it.
    /// The inputs are the ones this service was admitted with.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn data_parts(&self, profiles: bool) -> Result<crate::data::Parts> {
        require(self.paired && self.writer_lock.is_some())?;
        self.confirm()?;
        let taken = self
            .interface
            .as_ref()
            .is_some_and(interface::InterfacePins::ready_again);
        let (interface, link) = if taken { self.open_link()? } else { None }.unzip();
        Ok(crate::data::Parts {
            files: self.data_files(interface)?,
            link,
            profiles: profiles.then(|| self.data_profiles()).transpose()?,
        })
    }

    fn data_files(&self, interface: Option<File>) -> Result<files::Files> {
        let io = files::Files::open(files::Config {
            sms: self.data_input(DEBUG, true)?,
            interface,
            settings: self.data_input("etc/a22x", true)?,
            markers: self.data_input("run", true)?,
        })
        .map_err(|_| Fail::Policy)?;
        self.confirm()?;
        Ok(io)
    }

    fn data_profiles(&self) -> Result<crate::profiles::Profiles> {
        let index = self.data_input(INDEX, false)?;
        require(self.media_indices()?[0] == mark(&index.metadata().map_err(|_| Fail::Policy)?))?;
        let files = a22x_profile_io::Files::open(a22x_profile_io::Config {
            run: self.data_input("run", true)?,
            policy: self.data_input("etc/a22x", true)?,
            catalogues: self.data_input(CATALOGUES, true)?,
            data: Some(index),
        })
        .map_err(|_| Fail::Policy)?;
        let store = a22x_profile_io::open_records(|| self.home_root()).map_err(|_| Fail::Policy)?;
        self.confirm()?;
        crate::profiles::Profiles::new(files, store).map_err(|_| Fail::Policy)
    }
}

impl Profile {
    // R1 has no channel grant. Use only the dedicated SIM1 input and the
    // selected helper whose ELF was sealed by native_r::verify_helpers.
    // No receiver or state directory is needed on kernels without this pair.
    #[cfg(feature = "service")]
    pub fn selected_cb(&self) -> Result<Option<a22x_cb_watcher::Config>> {
        require(self.paired && self.writer_lock.is_some())?;
        self.confirm()?;
        for node in ["cb_heads", "cb0"] {
            let name = format!("{DEBUG}/{node}");
            let file = match self.data_input(&name, false) {
                Ok(file) => file,
                Err(_) if missing(&self.root.join(name)) => return Ok(None),
                Err(error) => return Err(error),
            };
            let md = file.metadata().map_err(|_| Fail::Policy)?;
            require(md.mode() & 0o7777 == 0o400)?;
        }
        let notify = self.program("run/a22x-selected/lib/a22x-modem/a22x-notify", true)?;
        self.cb_config(notify).map(Some)
    }

    // The isolated fixture has its own pinned, native receipt probe. No
    // desktop executable, alternate path, or channel writer is admitted.
    #[cfg(not(feature = "service"))]
    pub fn fixture_cb(&self) -> Result<Option<(a22x_cb_watcher::Config, u64)>> {
        use a22x_telephony::passive::{healthy_run, MAX_STATE};
        const PROBE: &str = "run/cb-test-only";
        const SHA: &str = "f0313a625b9ac114fc6ed5d797d745e759aec5c492cc329f409a3a5423380f68";
        if [PROBE, "n084/cb_heads", "n084/cb0"]
            .iter()
            .any(|name| missing(&self.root.join(name)))
        {
            return Ok(None);
        }
        self.confirm()?;
        let notify = self.data_input(PROBE, false)?;
        let before = mark(&notify.metadata().map_err(|_| Fail::Policy)?);
        let helper = bytes(&self.root.join(PROBE), self.uid, Some(0o700), 65536)?;
        require(digest(&helper) == SHA && before == stamp(&self.root.join(PROBE))?)?;
        let raw = bytes(
            &self.root.join("n084/state"),
            self.uid,
            None,
            MAX_STATE as u64,
        )?;
        let first = std::str::from_utf8(&raw)
            .ok()
            .and_then(|s| {
                s.split_ascii_whitespace()
                    .find_map(|v| v.strip_prefix("t_first="))
            })
            .and_then(|v| v.parse().ok())
            .ok_or(Fail::Policy)?;
        let run = healthy_run(&raw, first).map_err(|_| Fail::Policy)?;
        Ok(Some((self.cb_config(notify)?, run)))
    }

    fn cb_config(&self, notify: File) -> Result<a22x_cb_watcher::Config> {
        // This directory is a sibling of the separately sealed n084 journal.
        // private_state requires the selected writer lock. Watcher::open
        // independently locks the FD and checks the bounded receipt format.
        const JOURNAL: &str = "var/lib/a22x-mm-native-cb.v1";
        let journal = self.private_state(JOURNAL)?;
        let dir = journal.metadata().map_err(|_| Fail::Policy)?;
        let path = self.root.join(JOURNAL);
        for item in path.read_dir().map_err(|_| Fail::Policy)? {
            let item = item.map_err(|_| Fail::Policy)?;
            let md = item.metadata().map_err(|_| Fail::Policy)?;
            require(
                item.file_name() == "receipts"
                    && md.is_file()
                    && md.uid() == self.uid
                    && md.dev() == dir.dev()
                    && md.nlink() == 1
                    && md.mode() & 0o7777 == 0o600
                    && md.len() > 0,
            )?;
        }
        require(stamp(&path)? == mark(&dir))?;
        let config = a22x_cb_watcher::Config {
            journal,
            sources: self.data_input(DEBUG, true)?,
            notify,
            null: OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open("/dev/null")
                .map_err(|_| Fail::Policy)?,
        };
        self.confirm()?;
        Ok(config)
    }
}
