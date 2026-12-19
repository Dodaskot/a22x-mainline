// SPDX-License-Identifier: MIT
//! Descriptor-relative access to the five read-only HOME inputs.
//!
//! The caller supplies a trusted directory and the destination storage.
//! Only node identities survive a read. No parser, request path or logging.
#![deny(unsafe_op_in_unsafe_fn)]

mod sys;

use std::ffi::CStr;
use std::fs::File;
use std::io::Read;
use std::marker::PhantomData;
use std::rc::Rc;
use sys::{Identity, Owner};

/// An opaque failure intentionally contains no paths or record bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Error;

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("metadata unavailable")
    }
}
impl std::error::Error for Error {}

fn require(ok: bool) -> Result<(), Error> {
    ok.then_some(()).ok_or(Error)
}

/// Closed set of readable nodes. There is no write-capable variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    State,
    Head,
    Dual,
    Home,
    Sec,
}

impl Node {
    const REQUIRED: [Node; 4] = [Node::State, Node::Head, Node::Dual, Node::Home];

    const fn name(self) -> &'static CStr {
        match self {
            Self::State => c"state",
            Self::Head => c"home_head_v1",
            Self::Dual => c"dual_v1",
            Self::Home => c"home_v1",
            Self::Sec => c"sec",
        }
    }

    /// Maximum complete record size including the terminating LF.
    pub const fn max_len(self) -> usize {
        match self {
            Self::State => 8192,
            Self::Head => 128,
            Self::Dual => 1600,
            Self::Home => 512,
            Self::Sec => 10999,
        }
    }

    /// Zero means that the kernel has no settled record at this moment.
    fn read_into(self, file: &mut impl Read, dst: &mut [u8]) -> Result<usize, Error> {
        let capacity = dst.len().min(self.max_len());
        require(capacity != 0)?;
        let mut size = match file.read(&mut dst[..capacity]) {
            Ok(size) => size,
            Err(e) if matches!(e.raw_os_error(), Some(libc::EAGAIN | libc::ENODATA)) => {
                return Ok(0);
            }
            Err(_) => return Err(Error),
        };
        require(size != 0)?;
        if self == Self::Sec {
            // The opaque stream can arrive in parts. The other four nodes
            // must each produce one complete read and then EOF.
            while size < capacity {
                let more = file.read(&mut dst[size..capacity]).map_err(|_| Error)?;
                if more == 0 {
                    break;
                }
                size += more;
            }
        }
        let bytes = &dst[..size];
        require(bytes.last() == Some(&b'\n'))?;
        if self != Self::Sec {
            require(bytes.iter().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'=' | b' ' | b'\n' | b'-')
            }))?;
        }
        // A short destination is permitted only for a complete record.
        // Never accept a truncated prefix, including one ending in LF.
        if self != Self::Sec || size == capacity {
            require(file.read(&mut [0]).map_err(|_| Error)? == 0)?;
        }
        Ok(size)
    }
}

/// A terminal, single-thread reader. The supplied directory stays pinned
/// until close. Every record descriptor is opened afresh and closed before
/// returning. A read or verification error permanently closes this instance.
///
/// The thread constraint and exclusive mutable borrow replace dynamic
/// same-thread and reentrancy checks.
///
/// ```compile_fail
/// fn sendable<T: Send>() {}
/// sendable::<a22x_profile_fs::Store>();
/// ```
pub struct Store {
    open: Option<Directory>,
    _thread: PhantomData<Rc<()>>,
}

impl Store {
    /// Require real and effective UID zero, root-owned entries, and a
    /// read-only directory FD opened with O_DIRECTORY, O_NOFOLLOW and
    /// O_CLOEXEC. The caller must independently verify path ancestors.
    pub fn open(root: File) -> Result<Self, Error> {
        Self::open_for(root, Owner::ROOT)
    }

    fn open_for(root: File, owner: Owner) -> Result<Self, Error> {
        let key = sys::directory(&root, owner)?;
        let mut files = [key; Node::REQUIRED.len()];
        for (i, node) in Node::REQUIRED.into_iter().enumerate() {
            let id = sys::entry(&root, node, owner)?;
            require(id.device == key.device && !files[..i].contains(&id))?;
            files[i] = id;
        }
        require(sys::directory(&root, owner)? == key)?;
        Ok(Self {
            open: Some(Directory {
                root,
                owner,
                key,
                files,
            }),
            _thread: PhantomData,
        })
    }

    /// Compare a fresh caller-provided handle against the pinned root.
    /// A directory FD alone cannot detect rebinding of its original pathname.
    pub fn verify_root(&mut self, current: &File) -> Result<(), Error> {
        self.checked(|dir| {
            require(sys::directory(current, dir.owner)? == dir.key)?;
            dir.verify()
        })
    }

    /// Return the number of complete, validated bytes in the supplied buffer.
    /// Clear the unused suffix on success and the entire destination on error.
    /// The caller is responsible for clearing the returned bytes after use.
    /// A record which the kernel is still updating is an error for this read
    /// only. Every other failure closes the store.
    pub fn read(&mut self, node: Node, dst: &mut [u8]) -> Result<usize, Error> {
        let result = self
            .checked(|dir| dir.open_node(node)?.read(dst))
            .and_then(|size| require(size != 0).map(|()| size));
        dst[result.unwrap_or(0)..].fill(0);
        result
    }

    fn checked<T>(
        &mut self,
        action: impl FnOnce(&Directory) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let result = self.open.as_ref().ok_or(Error).and_then(action);
        if result.is_err() {
            self.close();
        }
        result
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    pub fn is_closed(&self) -> bool {
        self.open.is_none()
    }
}

struct Directory {
    root: File,
    owner: Owner,
    key: Identity,
    files: [Identity; 4],
}

impl Directory {
    fn verify(&self) -> Result<(), Error> {
        require(sys::directory(&self.root, self.owner)? == self.key)
    }

    fn open_node(&self, node: Node) -> Result<Record<'_>, Error> {
        self.verify()?;
        let key = sys::entry(&self.root, node, self.owner)?;
        if node == Node::Sec {
            // Optional. Its identity is scoped to this one read only.
            require(key.device == self.key.device && !self.files.contains(&key))?;
        } else {
            require(self.files[node as usize] == key)?;
        }
        let file = sys::open_readonly(&self.root, node)?;
        require(sys::record(&file, self.owner)? == key)?;
        Ok(Record {
            parent: self,
            file,
            node,
            key,
        })
    }
}

struct Record<'a> {
    parent: &'a Directory,
    file: File,
    node: Node,
    key: Identity,
}

impl Record<'_> {
    fn read(mut self, dst: &mut [u8]) -> Result<usize, Error> {
        let size = self.node.read_into(&mut self.file, dst)?;
        require(sys::record(&self.file, self.parent.owner)? == self.key)?;
        if self.node == Node::Sec {
            // The optional entry has no lifetime pin beyond this read.
            // Compare its name while the descriptor still pins its inode.
            require(sys::entry(&self.parent.root, self.node, self.parent.owner)? == self.key)?;
        }
        sys::close(self.file)?;
        require(sys::entry(&self.parent.root, self.node, self.parent.owner)? == self.key)?;
        self.parent.verify()?;
        Ok(size)
    }
}

#[cfg(test)]
mod tests;
