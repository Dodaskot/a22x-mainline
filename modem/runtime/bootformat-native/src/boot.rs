// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{
    add, align, archive::pack_bounded, boot_id, gzip_decompress, unpack_newc, xz_decompress,
    xz_recovery, zeroed, zlib, Entries, Error, Result, LIMIT, MAX_RAMDISK_RAW,
};

const PAGE: usize = 2048;
const SIZE: usize = 1660;
const ID: std::ops::Range<usize> = 576..608;

enum Ramdisk {
    Gzip,
    RecoveryXz,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Boot<'a> {
    pub header: &'a [u8],
    pub kernel: &'a [u8],
    pub ramdisk: &'a [u8],
    pub dtb: &'a [u8],
}

impl std::fmt::Debug for Boot<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.debug_struct("Boot")
            .field("header_bytes", &self.header.len())
            .field("kernel_bytes", &self.kernel.len())
            .field("ramdisk_bytes", &self.ramdisk.len())
            .field("dtb_bytes", &self.dtb.len())
            .finish()
    }
}

// Internal helper used only after checking the complete 2048-byte header.
fn word(header: &[u8], pos: usize) -> usize {
    u32::from_le_bytes(header[pos..pos + 4].try_into().unwrap()) as usize
}

fn layout(kernel: usize, ramdisk: usize, dtb: usize) -> Result<(usize, usize, usize)> {
    let ro = add(PAGE, align(kernel, PAGE)?)?;
    let doff = add(ro, align(ramdisk, PAGE)?)?;
    Ok((ro, doff, add(doff, align(dtb, PAGE)?)?))
}

/// Validate the caller's partition limit before any allocation or compression.
pub fn check_partition(limit: usize) -> Result<()> {
    if !(1..=LIMIT).contains(&limit) {
        return Err(Error::Invalid("invalid-partition"));
    }
    Ok(())
}

impl<'a> Boot<'a> {
    pub fn parse(raw: &'a [u8]) -> Result<Self> {
        if !(PAGE..=LIMIT).contains(&raw.len()) || !raw.starts_with(b"ANDROID!") {
            return Err(Error::Invalid("boot-header"));
        }
        let header = &raw[..PAGE];
        let (ks, rs, ds) = (word(header, 8), word(header, 16), word(header, 1648));
        if word(header, 36) != PAGE
            || word(header, 40) != 2
            || word(header, 24) != 0
            || header[1632..1644] != [0; 12]
            || word(header, 1644) != SIZE
            || ks == 0
            || rs == 0
            || ds == 0
            || header[SIZE..].iter().any(|&v| v != 0)
        {
            return Err(Error::Invalid("unsupported-boot"));
        }
        let (ro, doff, len) = layout(ks, rs, ds).map_err(|_| Error::Invalid("boot-size"))?;
        if len != raw.len()
            || raw[PAGE + ks..ro].iter().any(|&v| v != 0)
            || raw[ro + rs..doff].iter().any(|&v| v != 0)
            || raw[doff + ds..].iter().any(|&v| v != 0)
        {
            return Err(Error::Invalid("boot-size"));
        }
        let image = Self {
            header,
            kernel: &raw[PAGE..PAGE + ks],
            ramdisk: &raw[ro..ro + rs],
            dtb: &raw[doff..doff + ds],
        };
        if image.header[ID] != boot_id(image.kernel, image.ramdisk, image.dtb)? {
            return Err(Error::Invalid("boot-id"));
        }
        Ok(image)
    }

    /// Build and independently reparse a new image. The original sections
    /// and all header bytes except ramdisk size and identifier are preserved.
    pub fn replace_ramdisk(&self, entries: &Entries, limit: usize) -> Result<Vec<u8>> {
        self.replace(entries, limit, Ramdisk::Gzip)
    }

    /// Explicitly select the recovery XZ profile for the outer ramdisk.
    /// Inner archive entries are opaque. No decoder or encoder fallback.
    pub fn replace_ramdisk_xz(&self, entries: &Entries, limit: usize) -> Result<Vec<u8>> {
        self.replace(entries, limit, Ramdisk::RecoveryXz)
    }

    fn replace(&self, entries: &Entries, limit: usize, codec: Ramdisk) -> Result<Vec<u8>> {
        check_partition(limit)?;
        if self.header.len() != PAGE {
            return Err(Error::Invalid("boot-header"));
        }
        let raw = pack_bounded(entries, MAX_RAMDISK_RAW)?;
        if unpack_newc(&raw)? != *entries {
            return Err(Error::Invalid("cpio-roundtrip"));
        }
        // As with zlib, allow expansion before computing the exact padded
        // image size. The partition limit is enforced before image allocation.
        let data = match codec {
            Ramdisk::Gzip => zlib::ramdisk_gzip(&raw)?,
            Ramdisk::RecoveryXz => xz_recovery(&raw, MAX_RAMDISK_RAW + (1 << 20))?,
        };
        let (ro, doff, len) = layout(self.kernel.len(), data.len(), self.dtb.len())?;
        if len > limit {
            return Err(Error::DoesNotFit(len));
        }
        let mut image = zeroed(len)?;
        image[..PAGE].copy_from_slice(self.header);
        image[16..20].copy_from_slice(&(data.len() as u32).to_le_bytes());
        image[ID].copy_from_slice(&boot_id(self.kernel, &data, self.dtb)?);
        image[PAGE..PAGE + self.kernel.len()].copy_from_slice(self.kernel);
        image[ro..ro + data.len()].copy_from_slice(&data);
        image[doff..doff + self.dtb.len()].copy_from_slice(self.dtb);
        let check = Boot::parse(&image)?;
        let decode = match codec {
            Ramdisk::Gzip => gzip_decompress,
            Ramdisk::RecoveryXz => xz_decompress,
        };
        if check.kernel != self.kernel
            || check.dtb != self.dtb
            || decode(check.ramdisk, raw.len())? != raw
        {
            return Err(Error::Invalid("boot-roundtrip"));
        }
        Ok(image)
    }
}
