"""Choose the native or explicitly requested QEMU ARM64 replay executable."""
from pathlib import Path
import os

HERE = Path(__file__).resolve().parents[1]
SYSROOT = os.environ.get("A22X_REPLAY_QEMU_SYSROOT")


def executable(name):
    if SYSROOT:
        return HERE / "target/aarch64-unknown-linux-gnu/release" / name
    return HERE / "target/release" / name


def command(program):
    if SYSROOT:
        return ["qemu-aarch64", "-L", str(Path(SYSROOT).resolve(strict=True)), str(program)]
    return [str(program)]
