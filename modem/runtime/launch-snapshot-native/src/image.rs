// SPDX-License-Identifier: GPL-2.0-or-later
//! The external runtime qualifies ELFs before acquisition. Rebind the exact
//! verified receipt to this pass and check every byte under independent pins.
use super::{require, Result};
use crate::fs::{retained, Folder, Meta};
use a22x_admission_native::sha256;
use a22x_mm_launch_native::{layout::*, Authority, Body, Entry, Image, Stamp, ROOT};
use a22x_release_pins as pins;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;

#[derive(Clone, Copy)]
struct Spec {
    path: &'static str,
    mode: u32,
    max: usize,
}
fn specs() -> Vec<Spec> {
    let mut list = Vec::with_capacity(FILES);
    let mut add = |path, mode, max| list.push(Spec { path, mode, max });
    for path in HELPERS {
        add(path, 0o755, MAX_FILE);
    }
    for (descriptor, executable) in COMPONENTS {
        add(executable, 0o755, MAX_FILE);
        add(descriptor, 0o644, MAX_DESCRIPTOR);
    }
    for path in MEDIA {
        add(path, 0o600, MAX_FILE);
    }
    for path in MARKERS {
        add(path, 0o644, 2);
    }
    add(STATUS, 0o644, MAX_RECEIPT);
    add(RUNTIME, 0o644, MAX_MANIFEST);
    list
}

fn split(key: &str) -> (&str, &str) {
    key.rsplit_once('/').unwrap_or(("", key))
}
fn child<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
    if folder.is_empty() {
        Some(path)
    } else {
        path.strip_prefix(folder)?.strip_prefix('/')
    }
}

pub(crate) struct Tree<'a> {
    root: &'a Folder,
    specs: Vec<Spec>,
    folders: BTreeMap<&'static str, Folder>,
}
impl<'a> Tree<'a> {
    pub fn new(root: &'a Folder) -> Result<Self> {
        let mut tree = Self {
            root,
            specs: specs(),
            folders: BTreeMap::new(),
        };
        let mut names = BTreeSet::new();
        let mut inodes = BTreeSet::from([root.meta.stamp.id.ino]);
        for spec in &tree.specs {
            for (i, _) in spec.path.match_indices('/') {
                names.insert(&spec.path[..i]);
            }
        }
        // Sorted parents precede their children. Never follow a path supplied
        // by a file, an environment variable or an observed directory entry.
        for path in names {
            let (parent, key) = split(path);
            let dir = tree.folder(parent)?.child(key, Some(0o755))?;
            let id = dir.meta.stamp.id;
            require(
                id.dev == root.meta.stamp.id.dev && inodes.insert(id.ino),
                "snapshot-folder-alias",
            )?;
            tree.folders.insert(path, dir);
        }
        tree.exact()?;
        Ok(tree)
    }
    fn folder(&self, path: &str) -> Result<&Folder> {
        if path.is_empty() {
            Ok(self.root)
        } else {
            self.folders.get(path).ok_or("snapshot-folder")
        }
    }
    fn exact(&self) -> Result<()> {
        for (key, dir) in
            std::iter::once(("", self.root)).chain(self.folders.iter().map(|(k, f)| (*k, f)))
        {
            if !key.is_empty() {
                let (parent, leaf) = split(key);
                dir.recheck(self.folder(parent)?, leaf, true)?;
            }
            let expected: BTreeSet<_> = self
                .specs
                .iter()
                .filter_map(|s| child(s.path, key))
                .filter_map(|tail| tail.split('/').next())
                .map(str::as_bytes)
                .collect();
            let names = dir.list(expected.len())?;
            require(
                names.iter().map(Vec::as_slice).eq(expected),
                "snapshot-inventory",
            )?;
        }
        Ok(())
    }

    pub fn measure(
        &self,
        run: &Folder,
        boot: &Folder,
        held: Option<&File>,
        auth: &Authority,
        verified_receipt: &[u8],
    ) -> Result<Frozen> {
        let mut rows = Vec::with_capacity(22);
        let mut remaining = MAX_SET;
        let mut executable = None;
        for spec in &self.specs {
            let (parent, key) = split(spec.path);
            let limit = if spec.mode == 0o755 {
                remaining.min(spec.max)
            } else {
                spec.max
            };
            let (fd, meta, data) = self.folder(parent)?.read(key, spec.mode, limit)?;
            require(
                meta.stamp.id.dev == self.root.meta.stamp.id.dev,
                "snapshot-device",
            )?;
            if spec.mode == 0o755 {
                remaining -= data.len();
            }
            if spec.path == MM {
                retained(&fd, meta)?;
                let file = if let Some(original) = held {
                    retained(original, meta)?;
                    original.try_clone().map_err(|_| "snapshot-dup")?
                } else {
                    fd
                };
                retained(&file, meta)?;
                executable = Some((file, meta));
            }
            if spec.path == STATUS {
                require(data == verified_receipt, "snapshot-verification-receipt")?;
            }
            if MARKERS.contains(&spec.path) {
                require(data == b"1\n", "snapshot-marker")?;
            }
            let body = if MEDIA.contains(&spec.path) {
                Content::Profile(sha256(data))
            } else {
                Content::Public(data)
            };
            rows.push(Row {
                path: spec.path,
                meta,
                body,
            });
        }
        for (dir, key, path, mode, max) in [
            (run, "a22x-selector.lock", LOCK, 0o600, 64),
            (boot, "native-r.pins", pins::PATH, 0o644, pins::MAX_BYTES),
        ] {
            let (_, meta, bytes) = dir.read(key, mode, max)?;
            rows.push(Row {
                path,
                meta,
                body: Content::Public(bytes),
            });
        }
        let (file, meta) = executable.ok_or("snapshot-mm-missing")?;
        require(rows.len() == FILES + 2, "snapshot-files")?;
        let verified = Frozen::new(Files { rows, file, meta }, self.root.meta.stamp);
        verified.image().check(auth)?;
        Ok(verified)
    }

    pub fn recheck(&self, run: &Folder, boot: &Folder, image: &Frozen) -> Result<()> {
        self.exact()?;
        let files = &image.files;
        for row in &files.rows {
            let (dir, key) = match row.path {
                LOCK => (run, "a22x-selector.lock"),
                pins::PATH => (boot, "native-r.pins"),
                path => {
                    let (folder, key) = split(path);
                    (self.folder(folder)?, key)
                }
            };
            require(dir.named(key)? == Some(row.meta), "snapshot-file-changed")?;
        }
        retained(&files.file, files.meta)?;
        self.root.recheck(run, "a22x-selected", true)
    }
}

enum Content {
    Public(Vec<u8>),
    Profile([u8; 32]),
}
struct Row {
    path: &'static str,
    meta: Meta,
    body: Content,
}
impl Row {
    fn entry(&self) -> Entry<'_> {
        let m = self.meta;
        let body = match &self.body {
            Content::Public(bytes) => Body::Bytes(bytes),
            Content::Profile(hash) => Body::PrivateProfile {
                size: m.size as usize,
                digest: *hash,
            },
        };
        // UID and GID have already been checked on the actual descriptor.
        Entry {
            path: self.path,
            stamp: m.stamp,
            uid: 0,
            gid: 0,
            mode: m.mode,
            links: m.links,
            body,
        }
    }
}
struct Files {
    rows: Vec<Row>,
    file: File,
    meta: Meta,
}

/// Entries borrow bytes in immutable heap allocations. Retain the allocations
/// privately until after the entry table is dropped. An Image is tied to &self.
pub(crate) struct Frozen {
    table: Box<[Entry<'static>]>,
    files: Files,
    stamp: Stamp,
}

impl Frozen {
    fn new(files: Files, stamp: Stamp) -> Self {
        let entries: Box<[_]> = files.rows.iter().map(Row::entry).collect();
        // SAFETY: the only non-static references are to Vec<u8> allocations
        // owned by files.rows. Moving Files never moves these allocations.
        // Frozen does not expose mutable access, cannot be cloned and drops
        // table before files. Every public view narrows the internal lifetime
        // to the borrow of this Frozen. Nothing returns a static entry.
        let table =
            unsafe { std::mem::transmute::<Box<[Entry<'_>]>, Box<[Entry<'static>]>>(entries) };
        Self {
            table,
            files,
            stamp,
        }
    }
    pub fn image(&self) -> Image<'_> {
        Image {
            path: ROOT,
            parent_chain_verified: true,
            before: self.stamp,
            after: self.stamp,
            files: &self.table[..FILES],
            lock: self.table[FILES],
            catalog: self.table[FILES + 1],
        }
    }
    pub fn executable(&self) -> Result<File> {
        retained(&self.files.file, self.files.meta)?;
        let file = self.files.file.try_clone().map_err(|_| "snapshot-dup")?;
        retained(&file, self.files.meta)?;
        Ok(file)
    }
}
