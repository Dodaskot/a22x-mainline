// SPDX-License-Identifier: GPL-2.0-or-later
//! a22x-nv build IMAGE        read the partitions and the layer, write one image
//! a22x-nv save DUMP          keep what the modem has changed since `build`
//! a22x-nv list               names and sizes only, never any content
use a22x_nv_store::{device, image, layer, Error, Store};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::ExitCode;

const LAYERS: &str = "/var/lib/a22x-modem/nv-layer";
const SCRATCH: &str = "/run/a22x-nv-mount";

fn phone() -> Result<(Store, String), Error> {
    device::private_mounts()?;
    device::read(
        Path::new("/sys/class/block"),
        Path::new("/dev"),
        Path::new(SCRATCH),
    )
}

fn write_private(path: &str, data: &[u8]) -> Result<(), Error> {
    use std::io::Write;
    let temporary = format!("{path}.new");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)
        .map_err(|_| Error::Io)?;
    file.write_all(data).map_err(|_| Error::Io)?;
    drop(file);
    std::fs::rename(&temporary, path).map_err(|_| Error::Io)
}

fn run(args: &[String]) -> Result<String, Error> {
    let layers = std::env::var("A22X_NV_LAYERS").unwrap_or_else(|_| LAYERS.to_owned());
    match args {
        [command, out] if command == "build" => {
            let (mut store, id) = phone()?;
            let own = store.len();
            layer::apply(&layer::directory(Path::new(&layers), &id)?, &mut store)?;
            write_private(out, &image::encode(&store)?)?;
            Ok(format!(
                "{own} files from the partitions, {} with the layer, {} bytes",
                store.len(),
                store.bytes()
            ))
        }
        [command, dump] if command == "save" => {
            let now = image::decode(&std::fs::read(dump).map_err(|_| Error::Io)?)?;
            let (base, id) = phone()?;
            let dir = layer::directory(Path::new(&layers), &id)?;
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(&dir)
                    .map_err(|_| Error::Io)?;
            }
            let (written, gone) = layer::save(&dir, &base, &now)?;
            Ok(format!(
                "{written} changed files kept, {gone} deleted names"
            ))
        }
        [command] if command == "list" => {
            let (store, _) = phone()?;
            let mut out = String::new();
            for (path, data) in store.files() {
                out.push_str(&format!("{} {path}\n", data.len()));
            }
            Ok(out.trim_end().to_owned())
        }
        _ => Err(Error::Invalid),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            // The kind of failure only. No path below the drives, no content.
            eprintln!("a22x-nv: {error:?}");
            ExitCode::from(1)
        }
    }
}
