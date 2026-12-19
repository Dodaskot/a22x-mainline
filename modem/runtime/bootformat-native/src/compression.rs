// SPDX-License-Identifier: GPL-2.0-or-later
//! Pipe-only transforms with fixed executable paths and no caller arguments.
use crate::{Error, Result};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::process::{Command, Stdio};
use std::thread;

const GZIP: &str = "/usr/bin/gzip";
const XZ: &str = "/usr/bin/xz";

fn verify(path: &'static str) -> Result<()> {
    for name in ["/", "/usr", "/usr/bin", path] {
        let metadata = fs::symlink_metadata(name)?;
        let expected = if name == path {
            metadata.is_file() && metadata.mode() & 0o111 != 0
        } else {
            metadata.is_dir()
        };
        if !expected || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Err(Error::Invalid("untrusted-compressor"));
        }
    }
    Ok(())
}

fn collect(mut input: impl Read, max_output: usize) -> Result<Vec<u8>> {
    let mut buffer = [0; 32 * 1024];
    let mut result = Vec::new();
    loop {
        let budget = max_output - result.len();
        let wanted = buffer.len().min(budget.saturating_add(1));
        let n = match input.read(&mut buffer[..wanted]) {
            Ok(0) => return Ok(result),
            Ok(n) if n > budget => return Err(Error::OutputLimit),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        if result.capacity() - result.len() < n {
            let target = result
                .capacity()
                .saturating_mul(2)
                .max(result.len() + n)
                .min(max_output);
            result
                .try_reserve_exact(target - result.len())
                .map_err(|_| Error::Overflow)?;
        }
        result.extend_from_slice(&buffer[..n]);
    }
}

fn transform(
    path: &'static str,
    args: &[&str],
    input: &[u8],
    max_output: usize,
) -> Result<Vec<u8>> {
    verify(path)?;
    let failure = Error::Tool(if path == GZIP { "gzip" } else { "xz" });
    let mut child = Command::new(path)
        .env_clear()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Drain both outputs while writing. Stop the transform on the first byte
    // over budget even if the child has not yet consumed the entire input.
    let result = thread::scope(|scope| -> Result<_> {
        let mut stdin = child.stdin.take().ok_or(failure)?;
        let stdout = child.stdout.take().ok_or(failure)?;
        let mut stderr = child.stderr.take().ok_or(failure)?;
        let diagnostics = thread::Builder::new()
            .spawn_scoped(scope, move || io::copy(&mut stderr, &mut io::sink()))?;
        let writer = thread::Builder::new().spawn_scoped(scope, move || stdin.write_all(input))?;
        let output = collect(stdout, max_output);
        if output.is_err() {
            let _ = child.kill();
        }
        let written = writer.join().map_err(|_| failure)?;
        let drained = diagnostics.join().map_err(|_| failure)?;
        let output = output?;
        drained?;
        written?;
        Ok(output)
    });
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    match result {
        Err(Error::OutputLimit) => Err(Error::OutputLimit),
        _ if !status.success() => Err(failure),
        other => other,
    }
}

/// GNU gzip without name or timestamp. Fix the platform tag for portability.
pub fn gzip_compress(input: &[u8], max_output: usize) -> Result<Vec<u8>> {
    let mut output = transform(GZIP, &["-n", "-9", "-c"], input, max_output)?;
    if output.len() < 18 || !output.starts_with(&[31, 139, 8, 0, 0, 0, 0, 0, 2]) {
        return Err(Error::Invalid("gzip-header"));
    }
    output[9] = 255;
    Ok(output)
}

/// Reject other archive formats even when gzip supports auto-detection.
pub fn gzip_decompress(input: &[u8], max_output: usize) -> Result<Vec<u8>> {
    if !input.starts_with(&[31, 139, 8]) {
        return Err(Error::Invalid("gzip-header"));
    }
    transform(GZIP, &["-d", "-c"], input, max_output)
}

/// Deterministic XZ format, LZMA2 preset 9 and CRC32. Disable both automatic
/// down-tuning and multithreaded block boundaries.
pub fn xz_compress(input: &[u8], max_output: usize) -> Result<Vec<u8>> {
    transform(
        XZ,
        &[
            "--format=xz",
            "--threads=1",
            "--check=crc32",
            "-9",
            "--no-adjust",
            "--memlimit-compress=768MiB",
            "-c",
        ],
        input,
        max_output,
    )
}

/// Recovery-compatible outer ramdisk profile. Keep the 16 MiB dictionary
/// separate from the existing inner archive's preset and output bound.
pub fn xz_recovery(input: &[u8], max_output: usize) -> Result<Vec<u8>> {
    transform(
        XZ,
        &[
            "--format=xz",
            "--threads=1",
            "--check=crc32",
            "--no-adjust",
            "--memlimit-compress=768MiB",
            "--lzma2=preset=9e,dict=16MiB",
            "-c",
        ],
        input,
        max_output,
    )
}

/// Cap the XZ dictionary independently of the caller's output bound.
pub fn xz_decompress(input: &[u8], max_output: usize) -> Result<Vec<u8>> {
    transform(
        XZ,
        &[
            "--format=xz",
            "--threads=1",
            "--memlimit-decompress=128MiB",
            "-d",
            "-c",
        ],
        input,
        max_output,
    )
}
