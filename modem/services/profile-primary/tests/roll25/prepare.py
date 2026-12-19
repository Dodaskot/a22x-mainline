"""Generate an isolated fixture crate from an immutable MM archive.

No shipping source is changed. Each original Rust source file is a byte-for-byte
prefix of that file in the fixture. The extra modules only exist for tests.
"""
import hashlib
import os
from pathlib import Path
import shutil

here = Path(__file__).resolve().parent
dst = Path(os.environ["RUNNER"]).resolve()
src = dst.parent / "mm-daemon"
assert dst.name == "roll25-offline" and src.is_dir()
dst.mkdir(exist_ok=True)
shutil.copytree(src / "src", dst / "src", dirs_exist_ok=True)
shutil.copytree(src / "profile", dst / "profile", dirs_exist_ok=True)
cargo = (src / "Cargo.toml").read_text()
assert cargo.count("a22x-mm-sim-state") == 0
cargo = cargo.replace('name = "a22x-modemd"', 'name = "roll25-offline"')
cargo = cargo.replace('[dependencies]', '[dependencies]\na22x-mm-sim-state = { path = "../../mm-sim-state" }')
(dst / "Cargo.toml").write_text(cargo)
if not (dst / "Cargo.lock").exists():
    shutil.copyfile(src / "Cargo.lock", dst / "Cargo.lock")
for module, child in (("profiles", "primary"), ("primary", "verify_primary"), ("service", "verify_service"), ("source", "verify_source")):
    with (dst / "src" / (module + ".rs")).open("ab") as out:
        out.write(f'\n#[cfg(test)]\n#[allow(dead_code)]\n#[path = "{child}.rs"]\npub(crate) mod {child};\n'.encode())
for name in ("verify_primary.rs", "verify_service.rs", "verify_source.rs"):
    shutil.copyfile(here / name, dst / "src" / name)
for path in sorted((src / "src").rglob("*.rs")):
    rel = path.relative_to(src)
    raw = path.read_bytes()
    tested = (dst / rel).read_bytes()
    assert tested.startswith(raw)
    if path.name not in ("profiles.rs", "primary.rs", "service.rs", "source.rs"):
        assert tested == raw
    print(hashlib.sha256(raw).hexdigest(), str(rel), hashlib.sha256(tested).hexdigest())
