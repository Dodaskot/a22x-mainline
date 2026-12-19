//! Only synthetic fixture files in a private temporary staging directory.
//! Receipts go to the fixture's regular file. No real queue endpoint.
#![forbid(unsafe_code)]
use a22x_telephony::{
    backend::Backend,
    sms_store::{Layout, ReceiptSink, StoreError, MAX_SNAPSHOT},
};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::num::NonZeroU32;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn invalid() -> io::Error {
    io::ErrorKind::InvalidInput.into()
}

fn check_directory(path: &Path, uid: u32) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o7777 != 0o700 {
        return Err(invalid());
    }
    Ok(())
}

struct Mock {
    base: PathBuf,
    uid: u32,
    mode: Layout,
    calls: u32,
    fault: bool,
    crash: bool,
}
impl Mock {
    fn dir(&self) -> io::Result<PathBuf> {
        let dir = self.base.join("source");
        check_directory(&self.base, self.uid)?;
        check_directory(&dir, self.uid)?;
        Ok(dir)
    }
    fn file(&self, name: &str, write: bool) -> io::Result<fs::File> {
        let path = self.dir()?.join(name);
        let mode = if name == "inbox2" { 0o400 } else { 0o600 };
        let m = fs::symlink_metadata(&path)?;
        if !m.is_file() || m.uid() != self.uid || m.mode() & 0o7777 != mode || m.nlink() != 1 {
            return Err(invalid());
        }
        let file = OpenOptions::new()
            .read(true)
            .write(write)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)?;
        let current = file.metadata()?;
        if m.ino() != current.ino() || m.dev() != current.dev() {
            return Err(invalid());
        }
        Ok(file)
    }
    fn snapshot(&self, buf: &mut Vec<u8>) -> io::Result<()> {
        buf.clear();
        let name = if self.mode == Layout::Inbox2 {
            "inbox2"
        } else {
            "inbox"
        };
        self.file(name, false)?
            .take((MAX_SNAPSHOT + 1) as u64)
            .read_to_end(buf)?;
        Ok(())
    }
}
impl ReceiptSink for Mock {
    fn confirm(&mut self, sequence: u32) -> io::Result<()> {
        let mut file = self.file("inbox", true)?;
        file.set_len(0)?;
        self.calls += 1;
        writeln!(file, "{sequence}")?;
        if self.crash {
            std::process::exit(19)
        }
        if self.fault {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }
}

fn run() -> io::Result<bool> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [path, layout, options @ ..] = args.as_slice() else {
        return Err(invalid());
    };
    let base = PathBuf::from(path);
    let uid = fs::metadata("/proc/self")?.uid();
    let parent = base.parent().ok_or_else(invalid)?;
    if parent != Path::new("/tmp") {
        let lab = parent
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(invalid)?;
        if !lab.starts_with("a22x-storage-lab-") || std::env::current_dir()? != base {
            return Err(invalid());
        }
        check_directory(parent, uid)?;
    }
    let suffix = base
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix("a22x-store-test-"))
        .ok_or_else(invalid)?;
    if suffix.len() < 6
        || suffix.len() > 48
        || !suffix
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || base.canonicalize()? != base
    {
        return Err(invalid());
    }
    check_directory(&base, uid)?;
    let mode = match layout.as_str() {
        "n084" => Layout::Inbox2,
        "legacy" => Layout::Legacy,
        _ => return Err(invalid()),
    };
    let flag = match options {
        [] => "",
        [flag]
            if matches!(
                flag.as_str(),
                "--lost" | "--crash" | "--interactive" | "--idle"
            ) =>
        {
            flag.as_str()
        }
        _ => return Err(invalid()),
    };
    let mut sink = Mock {
        base: base.clone(),
        uid,
        mode,
        calls: 0,
        fault: flag == "--lost",
        crash: flag == "--crash",
    };
    let mut core = Backend::new(NonZeroU32::new(9).unwrap());
    if let Err(e) = core.attach_sms_store(&base.join("storage"), mode, 0) {
        println!("err {e:?} 0");
        return Ok(false);
    }
    let interactive = flag == "--interactive";
    let mut control = io::stdin().lock();
    let mut snapshot = Vec::new();
    if interactive {
        println!("ready");
        io::stdout().flush()?;
    }
    if flag == "--idle" {
        for i in 1..=8 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            sink.snapshot(&mut snapshot)?;
            if !snapshot.is_empty()
                || core
                    .store_incoming_sms(&snapshot, 50 * i, &mut sink)
                    .is_err()
            {
                return Err(invalid());
            }
        }
        println!("idle 8");
        return Ok(true);
    }
    for i in 1..=100_000 {
        if interactive {
            let mut line = String::new();
            if control.by_ref().take(3).read_line(&mut line)? == 0 || line == "q\n" {
                return Ok(true);
            }
            if line != "r\n" {
                return Err(invalid());
            }
        }
        sink.snapshot(&mut snapshot)?;
        let result = core.store_incoming_sms(&snapshot, i, &mut sink);
        match result {
            Ok(c) => println!(
                "ok {} {} {} {} {}",
                c.created, c.existing, c.confirmed, c.already_confirmed, sink.calls
            ),
            Err(e) => {
                println!("err {e:?} {}", sink.calls);
                if e == StoreError::ConfirmationUnknown {
                    io::stdout().flush()?
                }
            }
        }
        if !interactive {
            return Ok(result.is_ok());
        }
        io::stdout().flush()?;
    }
    Err(invalid())
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(2),
        Err(_) => ExitCode::from(3),
    }
}
