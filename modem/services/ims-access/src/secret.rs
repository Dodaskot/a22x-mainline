// SPDX-License-Identifier: GPL-2.0-or-later
//! Zero subscriber and key material when its owner goes away. No Debug,
//! Display, Clone or serialization exists for either type.
use std::ops::Deref;

pub(crate) fn wipe(bytes: &mut [u8]) {
    bytes.fill(0);
    // Keep the store although nothing in this program reads it again.
    std::hint::black_box(bytes);
}

/// A fixed-size key.
pub struct Secret<const N: usize>([u8; N]);

impl<const N: usize> Secret<N> {
    pub(crate) fn new(bytes: &[u8; N]) -> Self {
        Self(*bytes)
    }
}

impl<const N: usize> Deref for Secret<N> {
    type Target = [u8; N];
    fn deref(&self) -> &[u8; N] {
        &self.0
    }
}

impl<const N: usize> Drop for Secret<N> {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// A modem reply, a subscriber identity or a message which contains one.
/// The allocation is never grown, so no stale copy stays on the heap.
pub struct Sensitive(Vec<u8>);

impl Sensitive {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
    #[cfg(feature = "swu")]
    pub(crate) fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
    pub(crate) fn text(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or_default()
    }
}

impl From<String> for Sensitive {
    fn from(text: String) -> Self {
        Self(text.into_bytes())
    }
}

impl Deref for Sensitive {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for Sensitive {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}
