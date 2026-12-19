// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic sections with explicit offsets. No image files are read or written.
use a22x_bootformat_native::*;

fn put(raw: &mut [u8], at: usize, value: u32) {
    raw[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn synthetic() -> Vec<u8> {
    let mut image = vec![0; 10240];
    image[..8].copy_from_slice(b"ANDROID!");
    for (pos, value) in [
        (8, 2049),
        (16, 7),
        (36, 2048),
        (40, 2),
        (1644, 1660),
        (1648, 57),
    ] {
        put(&mut image, pos, value);
    }
    image[52..60].copy_from_slice(b"test-v2!");
    image[1652..1660].fill(0x36);
    image[2048..4097].fill(0x5a);
    image[6144..6151].copy_from_slice(b"ramdisk");
    image[8192..8249].fill(0x91);
    let id = boot_id(&image[2048..4097], &image[6144..6151], &image[8192..8249]).unwrap();
    image[576..608].copy_from_slice(&id);
    image
}

fn tree() -> Entries {
    Entries::from([
        ("run".into(), Entry::new(0o40755, [])),
        ("run/app".into(), Entry::new(0o100755, b"synthetic")),
        ("alias".into(), Entry::new(0o120777, b"run/app")),
    ])
}

#[test]
fn parsed_sections_are_borrowed_from_the_exact_offsets() {
    let image = synthetic();
    let boot = Boot::parse(&image).unwrap();
    for (slice, range) in [
        (boot.header, 0..2048),
        (boot.kernel, 2048..4097),
        (boot.ramdisk, 6144..6151),
        (boot.dtb, 8192..8249),
    ] {
        assert_eq!(slice.as_ptr(), image[range.clone()].as_ptr());
        assert_eq!(slice, &image[range]);
    }
    assert_eq!(boot.header[596..608], [0; 12]);
}

#[test]
fn rejects_unsupported_layout_truncation_overflow_and_bad_padding() {
    let image = synthetic();
    for cut in 0..image.len() {
        assert!(Boot::parse(&image[..cut]).is_err());
    }
    for i in [0, 7, 24, 36, 40, 1632, 1636, 1643, 1644, 1660, 2047] {
        let mut bad = image.clone();
        bad[i] ^= 1;
        let expected = if i < 8 {
            "boot-header"
        } else {
            "unsupported-boot"
        };
        assert_eq!(Boot::parse(&bad).unwrap_err(), Error::Invalid(expected));
    }
    for i in [8, 16, 1648] {
        let mut bad = image.clone();
        put(&mut bad, i, 0);
        assert_eq!(
            Boot::parse(&bad).unwrap_err(),
            Error::Invalid("unsupported-boot")
        );
        put(&mut bad, i, u32::MAX);
        assert_eq!(Boot::parse(&bad).unwrap_err(), Error::Invalid("boot-size"));
    }
    for i in [4097, 6143, 6151, 8191, 8249, 10239] {
        let mut bad = image.clone();
        bad[i] ^= 1;
        assert_eq!(Boot::parse(&bad).unwrap_err(), Error::Invalid("boot-size"));
    }
    for i in [576, 595, 596, 607, 2048, 4096, 6144, 6150, 8192, 8248] {
        let mut bad = image.clone();
        bad[i] ^= 1;
        assert_eq!(Boot::parse(&bad).unwrap_err(), Error::Invalid("boot-id"));
    }
    let mut over = image;
    over.resize(LIMIT + 1, 0);
    assert_eq!(
        Boot::parse(&over).unwrap_err(),
        Error::Invalid("boot-header")
    );
}

#[test]
fn replacement_is_deterministic_and_rechecks_the_padded_partition_size() {
    let image = synthetic();
    let boot = Boot::parse(&image).unwrap();
    let entries = tree();
    let replaced = boot.replace_ramdisk(&entries, LIMIT).unwrap();
    let result = Boot::parse(&replaced).unwrap();
    assert_eq!(result.kernel, boot.kernel);
    assert_eq!(result.dtb, boot.dtb);
    assert_eq!(&result.ramdisk[..10], &[31, 139, 8, 0, 0, 0, 0, 0, 2, 255]);
    assert_eq!(
        unpack_newc(&gzip_decompress(result.ramdisk, 4096).unwrap()).unwrap(),
        entries
    );
    for range in [0..16, 20..576, 608..2048] {
        assert_eq!(&result.header[range.clone()], &boot.header[range]);
    }
    assert_eq!(
        boot.replace_ramdisk(&entries, replaced.len()).unwrap(),
        replaced
    );
    assert_eq!(result.replace_ramdisk(&entries, LIMIT).unwrap(), replaced);
    let too_small = boot
        .replace_ramdisk(&entries, replaced.len() - 1)
        .unwrap_err();
    assert_eq!(too_small, Error::DoesNotFit(replaced.len()));
    assert_eq!(too_small.to_string(), "boot-does-not-fit-10240-bytes");
    for limit in [0, LIMIT + 1, usize::MAX] {
        assert_eq!(
            boot.replace_ramdisk(&entries, limit),
            Err(Error::Invalid("invalid-partition"))
        );
    }
}

#[test]
fn rejects_invalid_tree_before_encoding_a_new_image() {
    let image = synthetic();
    let boot = Boot::parse(&image).unwrap();
    let mut invalid = tree();
    invalid.remove("run");
    assert_eq!(
        boot.replace_ramdisk(&invalid, LIMIT),
        Err(Error::Invalid("cpio-ancestor"))
    );
    assert_eq!(
        boot.replace_ramdisk_xz(&invalid, LIMIT),
        Err(Error::Invalid("cpio-ancestor"))
    );
    let sentinel = Entries::from([("TRAILER!!!".into(), Entry::default())]);
    assert!(boot.replace_ramdisk(&sentinel, LIMIT).is_err());
    assert!(boot.replace_ramdisk_xz(&sentinel, LIMIT).is_err());
}

#[test]
fn nested_xz_newc_survives_gzip_ramdisk_replacement_and_readback() {
    let image = synthetic();
    let boot = Boot::parse(&image).unwrap();
    let tree = tree();
    let inner = pack_newc(&tree).unwrap();
    let xz = xz_compress(&inner, 4096).unwrap();
    let rd = Entries::from([
        ("fixture.cpio.xz".into(), Entry::new(0o100600, xz)),
        ("init".into(), Entry::new(0o100755, b"synthetic")),
    ]);
    let replaced = boot.replace_ramdisk(&rd, LIMIT).unwrap();
    let parsed = Boot::parse(&replaced).unwrap();
    let decoded = unpack_newc(&gzip_decompress(parsed.ramdisk, 4096).unwrap()).unwrap();
    assert_eq!(decoded, rd);
    let raw = xz_decompress(&decoded["fixture.cpio.xz"].data, inner.len()).unwrap();
    assert_eq!(unpack_newc(&raw).unwrap(), tree);
}

#[test]
fn recovery_xz_roundtrip_preserves_sections_inner_bytes_and_exact_budget() {
    let image = synthetic();
    let boot = Boot::parse(&image).unwrap();
    let mut entries = tree();
    let nested = xz_compress(&pack_newc(&entries).unwrap(), 4096).unwrap();
    entries.insert("fixture.cpio.xz".into(), Entry::new(0o100600, nested));
    for limit in [0, LIMIT + 1, usize::MAX] {
        assert_eq!(
            boot.replace_ramdisk_xz(&entries, limit),
            Err(Error::Invalid("invalid-partition"))
        );
    }

    let gzip = boot.replace_ramdisk(&entries, LIMIT).unwrap();
    let source = Boot::parse(&gzip).unwrap();
    let xz = source.replace_ramdisk_xz(&entries, LIMIT).unwrap();
    let result = Boot::parse(&xz).unwrap();
    assert_eq!(result.kernel, boot.kernel);
    assert_eq!(result.dtb, boot.dtb);
    for range in [0..16, 20..576, 608..2048] {
        assert_eq!(&result.header[range.clone()], &boot.header[range]);
    }
    let raw = pack_newc(&entries).unwrap();
    assert_eq!(result.ramdisk, xz_recovery(&raw, LIMIT).unwrap());
    let unpacked = xz_decompress(result.ramdisk, raw.len()).unwrap();
    assert_eq!(unpacked, raw);
    assert_eq!(unpack_newc(&unpacked).unwrap(), entries);
    assert_eq!(result.replace_ramdisk_xz(&entries, xz.len()).unwrap(), xz);
    assert_eq!(
        source.replace_ramdisk_xz(&entries, xz.len() - 1),
        Err(Error::DoesNotFit(xz.len()))
    );
    assert_eq!(result.replace_ramdisk(&entries, LIMIT).unwrap(), gzip);
}
