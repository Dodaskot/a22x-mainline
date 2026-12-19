// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_bootformat_native::*;

type Transform = fn(&[u8], usize) -> Result<Vec<u8>>;

fn noisy(len: usize) -> Vec<u8> {
    let mut state = 0x5afe_2048_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect()
}

fn roundtrip(compress: Transform, decompress: Transform) {
    let bytes = noisy(200_001);
    let encoded = compress(&bytes, bytes.len() + 1024).unwrap();
    assert_eq!(compress(&bytes, encoded.len()).unwrap(), encoded);
    assert_eq!(compress(&bytes, 17), Err(Error::OutputLimit));
    assert_eq!(decompress(&encoded, bytes.len()).unwrap(), bytes);
    assert_eq!(
        decompress(&encoded, bytes.len() - 1),
        Err(Error::OutputLimit)
    );
    assert_eq!(decompress(&encoded, 1), Err(Error::OutputLimit));
    assert!(decompress(&encoded[..encoded.len() - 1], bytes.len()).is_err());
    let mut corrupt = encoded;
    let index = corrupt.len() / 2;
    corrupt[index] ^= 1;
    assert!(decompress(&corrupt, bytes.len()).is_err());
    let empty = compress(&[], 128).unwrap();
    assert!(decompress(&empty, 0).unwrap().is_empty());
}

#[test]
fn gzip_output_budget_crc_and_pipe_backpressure() {
    roundtrip(gzip_compress, gzip_decompress);
    let one = gzip_compress(b"abc", 1024).unwrap();
    assert_eq!(&one[..10], &[31, 139, 8, 0, 0, 0, 0, 0, 2, 255]);
    assert_eq!(
        gzip_decompress(&[&one[..], &one[..]].concat(), 6).unwrap(),
        b"abcabc"
    );
    assert!(gzip_decompress(b"not gzip", 1024).is_err());
}

#[test]
fn xz_crc32_output_budget_corruption_and_pipe_backpressure() {
    roundtrip(xz_compress, xz_decompress);
    let one = xz_compress(b"abc", 1024).unwrap();
    assert_eq!(&one[..8], b"\xfd7zXZ\0\0\x01");
    assert!(xz_decompress(&gzip_compress(b"abc", 1024).unwrap(), 1024).is_err());
    assert!(gzip_decompress(&one, 1024).is_err());
}

#[test]
fn recovery_xz_is_crc32_with_one_16_mib_lzma2_filter() {
    roundtrip(xz_recovery, xz_decompress);
    let encoded = xz_recovery(b"synthetic newc", 1024).unwrap();
    assert_eq!(&encoded[..8], b"\xfd7zXZ\0\0\x01");
    // The first XZ block follows the 12-byte stream header. Its optional
    // compressed and uncompressed lengths are variable-length integers.
    let flags = encoded[13];
    assert_eq!(flags & 0x3f, 0); // one filter and no reserved bits
    let end = 12 + (usize::from(encoded[12]) + 1) * 4 - 4;
    let mut fields = &encoded[14..end];
    for bit in [0x40, 0x80] {
        if flags & bit != 0 {
            let last = fields.iter().position(|b| b & 0x80 == 0).unwrap();
            fields = &fields[last + 1..];
        }
    }
    // LZMA2 filter ID, property length, dictionary code 24 (2 << 23).
    assert!(fields.starts_with(&[0x21, 1, 24]));
    assert!(gzip_decompress(&encoded, 4096).is_err());
}

#[test]
fn high_ratio_stops_when_the_first_additional_byte_arrives() {
    let plain = vec![0; 1 << 20];
    for (compress, decompress) in [
        (gzip_compress as Transform, gzip_decompress as Transform),
        (xz_compress, xz_decompress),
    ] {
        let compressed = compress(&plain, 4096).unwrap();
        assert_eq!(decompress(&compressed, 0), Err(Error::OutputLimit));
        assert_eq!(decompress(&compressed, 8192), Err(Error::OutputLimit));
        assert_eq!(decompress(&compressed, plain.len()).unwrap(), plain);
    }
}
