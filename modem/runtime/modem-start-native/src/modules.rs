// SPDX-License-Identifier: GPL-2.0-or-later
//! Retain the checked descriptors until startup has completed. Target-local
//! module arguments stay out of process arguments, logs and the launcher's ELF.
use crate::{Error, Result, ensure};
use a22x_kernel_set_native::Verified;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::sync::atomic::{Ordering, compiler_fence};

const MAX_PARAMS: usize = 65536;
pub(super) struct Parameters(Vec<u8>);

impl Drop for Parameters {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            // SAFETY: every byte is exclusively borrowed and initialized.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

impl Parameters {
    pub(super) fn read(mut source: impl Read) -> Result<Self> {
        // Allocate once. Normalize the old whitespace-delimited arguments
        // in place, keeping the whole initialized buffer for erasure.
        let mut bytes = Self(vec![0; MAX_PARAMS + 1]);
        let mut used = 0;
        loop {
            let n = source
                .read(&mut bytes.0[used..])
                .map_err(|_| Error::Unknown)?;
            if n == 0 {
                break;
            }
            used += n;
            ensure(used <= MAX_PARAMS)?;
        }
        ensure(bytes.0[..used].is_ascii() && !bytes.0[..used].contains(&0))?;
        let mut size = 0;
        let mut space = false;
        for i in 0..used {
            let c = bytes.0[i];
            if c.is_ascii_whitespace() {
                space = size != 0;
            } else {
                ensure(c.is_ascii_graphic())?;
                if space {
                    bytes.0[size] = b' ';
                    size += 1;
                    space = false;
                }
                bytes.0[size] = c;
                size += 1;
            }
        }
        ensure(size != 0)?;
        bytes.0[size..].fill(0);
        Ok(bytes)
    }

    pub(super) fn as_cstr(&self) -> Result<&std::ffi::CStr> {
        std::ffi::CStr::from_bytes_until_nul(&self.0).map_err(|_| Error::Unknown)
    }
}

/// The kernel receives one already validated group member. The exact
/// configuration is supplied directly, without invoking a shell or creating
/// a command line containing target-specific data.
pub(super) fn insert(group: &Verified, name: &str, options: &std::ffi::CStr) -> Result<()> {
    let fd = group.get(name).map_err(|_| Error::Unknown)?.as_raw_fd();
    ensure(fd > 2)?;
    // SAFETY: the live group holds the open module; options is NUL terminated.
    // Flags zero preserves the kernel's normal version/signature checks.
    let rc = unsafe { libc::syscall(libc::SYS_finit_module, fd, options.as_ptr(), 0) };
    ensure(rc == 0)
}

pub(super) fn finish_cold_init() -> Result<()> {
    // SAFETY: exactly the transient initializer loaded by this invocation.
    // No force flag, waiting loop or second attempt.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_delete_module,
            c"a22x_ccb_cold_init".as_ptr(),
            libc::O_NONBLOCK,
        )
    };
    ensure(rc == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_parameter_boundaries_and_whitespace() {
        for (input, expected) in [
            ("key=one", "key=one"),
            (" \n first=1  \tsecond=2\r\n", "first=1 second=2"),
            ("arg=a,b,c\nnext=x=y\n", "arg=a,b,c next=x=y"),
        ] {
            let p = Parameters::read(input.as_bytes()).unwrap();
            assert_eq!(p.as_cstr().unwrap().to_bytes(), expected.as_bytes());
            assert!(p.0[expected.len()..].iter().all(|&b| b == 0));
        }
        let max = vec![b'a'; MAX_PARAMS];
        assert_eq!(
            Parameters::read(&max[..])
                .unwrap()
                .as_cstr()
                .unwrap()
                .to_bytes()
                .len(),
            MAX_PARAMS
        );
    }

    #[test]
    fn no_partial_unknown_or_oversize_parameters() {
        for input in [b"".as_slice(), b"\n  ", b"foo=\0bar", b"\xff", b"x=1\x01"] {
            assert!(Parameters::read(input).is_err());
        }
        assert!(Parameters::read(&vec![b'a'; MAX_PARAMS + 1][..]).is_err());
        struct Interrupt(bool);
        impl Read for Interrupt {
            fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
                if self.0 {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                self.0 = true;
                data[0] = b'a';
                Ok(1)
            }
        }
        assert!(Parameters::read(Interrupt(false)).is_err());
    }
}
