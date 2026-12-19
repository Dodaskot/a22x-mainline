// SPDX-License-Identifier: GPL-2.0-or-later
//! Fixed-path Linux collector for the file half of a native R1 MM launch.
//! A successful capture proves consistency only. mm-launch-native still
//! needs the independently reviewed BOOT pins, media and service admission.
#![deny(unsafe_op_in_unsafe_fn)]
mod fs;
mod image;
mod journal;
#[cfg(test)]
mod tests;

pub use a22x_mm_launch_native::{Authority, Image, Journal, Result};
use fs::{Folder, Owner};
use std::fs::File;

fn require(ok: bool, reason: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(reason)
    }
}

fn require_run_mount(root: fs::Meta, run: fs::Meta) -> Result<()> {
    require(
        run.stamp.id.dev != root.stamp.id.dev,
        "snapshot-run-not-mount",
    )
}

pub struct Snapshot {
    image: image::Frozen,
    journal: journal::Proof,
}

impl Snapshot {
    /// First pass: None. Final pass: the descriptor cloned from the first
    /// pass. Every failure is terminal for this launch attempt.
    /// Supply the independently approved BOOT values and the exact complete
    /// stdout of a successful, separately verified a22x-runtime verify.
    /// Both passes must use the same receipt, including its terminal LF.
    pub fn capture(
        retained: Option<&File>,
        auth: &Authority,
        verified_receipt: &[u8],
    ) -> Result<Self> {
        #[cfg(test)]
        {
            let _ = (retained, auth, verified_receipt);
            Err("snapshot-live-disabled")
        }
        #[cfg(not(test))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // SAFETY: Linux credential queries have no arguments.
            let (uid, euid) = unsafe { (libc::getuid(), libc::geteuid()) };
            require(uid == 0 && euid == 0, "snapshot-not-root")?;
            let file = File::options()
                .read(true)
                .custom_flags(a22x_mm_launch_native::DIR_FLAGS)
                .open("/")
                .map_err(|_| "snapshot-open-root")?;
            let root = Folder::root(file, Owner(0, 0))?;
            Self::collect(&root, retained, auth, verified_receipt, || {})
        }
    }

    fn collect(
        root: &Folder,
        retained: Option<&File>,
        auth: &Authority,
        verified_receipt: &[u8],
        between: impl FnOnce(),
    ) -> Result<Self> {
        require(
            (1..=a22x_mm_launch_native::layout::MAX_RECEIPT).contains(&verified_receipt.len()),
            "snapshot-verification-receipt",
        )?;
        let run = root.child("run", Some(0o755))?;
        #[cfg(not(test))]
        require_run_mount(root.meta, run.meta)?;
        let boot = run.child("a22x", Some(0o755))?;
        let selected = run.child("a22x-selected", Some(0o755))?;
        require(
            selected.meta.stamp.id.dev == run.meta.stamp.id.dev,
            "snapshot-selected-device",
        )?;
        let var = root.child("var", None)?;
        let lib = var.child("lib", None)?;
        let scan = journal::Scan::new(&lib)?;
        let tree = image::Tree::new(&selected)?;
        let image = tree.measure(&run, &boot, retained, auth, verified_receipt)?;
        between();
        tree.recheck(&run, &boot, &image)?;
        let journal = scan.verify(&lib)?;
        lib.recheck(&var, "lib", false)?;
        var.recheck(root, "var", false)?;
        boot.recheck(&run, "a22x", true)?;
        run.recheck(root, "run", false)?;
        root.unchanged()?;
        Ok(Self { image, journal })
    }
    /// The table and every file body borrow this snapshot.
    ///
    /// ```compile_fail
    /// use a22x_launch_snapshot_native::{Snapshot, Image};
    /// fn leak(s: &Snapshot) -> Image<'static> { s.image() }
    /// ```
    pub fn image(&self) -> Image<'_> {
        self.image.image()
    }
    pub fn journal(&self) -> Journal<'_> {
        self.journal.journal()
    }
    pub fn executable(&self) -> Result<File> {
        self.image.executable()
    }
}
