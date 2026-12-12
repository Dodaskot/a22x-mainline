# GNOME Calls ModemManager provider for Debian 13 arm64

This package fixes two call-lifetime races in the ModemManager provider shipped with Debian's `gnome-calls 48.2-1`. A delayed D-Bus reply for a deleted modem call could create a phantom outgoing call. A disconnected call awaiting asynchronous deletion could also make Calls hang up a new incoming call. Calls continues to reject secondary calls while the first call is active.

The package contains source patches, a builder, a private-bus regression test and an installer with rollback. Use it on Debian arm64 with a running ModemManager voice modem, GNOME Calls managed by its user systemd service, and an idle calling session. The source change is limited to `plugins/provider/mm/calls-mm-origin.c`. The two patches apply after Debian's own patch series. [Debian source package](https://packages.debian.org/source/trixie/gnome-calls)

The two patches for the GNOME Calls source carry its GPL-3.0-or-later license. [License text](patches/COPYING)

## Build

Start in this directory on a Debian 13 (trixie) arm64 build system with the trixie `deb-src` repository enabled. Download the three source files using APT's authenticated Sources index. Use an ordinary user for extraction and compilation.

```sh
sudo apt-get update
sudo apt-get install build-essential dpkg-dev patch
sudo apt-get --no-install-recommends -Pnodoc build-dep gnome-calls=48.2-1
mkdir sources
(cd sources && apt-get source --download-only gnome-calls=48.2-1)
sh build.sh sources/gnome-calls_48.2-1.dsc build output
(cd output && sha256sum --check SHA256SUMS)
```

The script takes the .dsc path and two new directories. It verifies all source archives and both patch hashes, uses `dpkg-source` to unpack the Debian sources, runs the normal Debian architecture configuration, and builds the ModemManager provider with Ninja before and after applying the fixes. A Debian amd64 cross-build environment also works when it already has the arm64 build dependencies, AArch64 GCC and binutils. The resulting `output/libmm.so` is the candidate. `output/libmm-baseline.so` is the unmodified local control. The SHA-256 of the patched C source is `2064c9dba289e35ad26782fc43c5b4cb9b2d2f2f74ce29c0adc4f2bb291ec39b`.

For comparison, Debian trixie GCC 14.2.0-19cross1 and binutils 2.44-3 produced candidate SHA-256 `ff5f713e205804404d79f599af1340990e5becf2229cf2cb8d8b7d163d307ebe`. Changes to the toolchain may affect the ELF hash. Keep the SHA-256 of the candidate that passes your regression test. The installer targets the original binary package `gnome-calls:arm64 48.2-1`, including its executable and plugin hashes.

## Test the installed application with a synthetic modem

Use a Debian arm64 test environment containing the original Calls package along with the normal runtime dependencies. Run as an ordinary user. The test starts the real GUI application under Xvfb with fresh user and system buses and a simulated ModemManager.

```sh
sudo apt-get install gnome-calls=48.2-1 python3-gi dbus-daemon xvfb xauth fontconfig fonts-dejavu-core
bash tests/run.sh output/libmm.so
python3 -B deploy/test_deploy_plugin.py
GNOME_CALLS_PRIVATE_BUS_TEST=1 dbus-run-session -- /usr/bin/python3 -B deploy/test_private_bus.py
```

The first scenario requires the stock provider to expose a phantom `DIALING` object after deletion. The patched provider must leave the call list empty, then display and remove a subsequent incoming call. The second scenario delays deletion of an old call. The stock provider must send a hangup for the new call when the old call is already disconnected. The patched provider must let the new call ring. With an active old call, both providers must send one hangup. The harness returns failure if either control or candidate gives an unexpected result.

Pass an explicit stock plugin as the second argument if the test system already contains a replacement. For an amd64 host with QEMU user-mode, set `CALLS_TEST_SYSROOT` to an extracted Debian trixie arm64 runtime containing Calls, the original MM provider, all its shared libraries, the Folks key-file backend and compiled GSettings schemas. The D-Bus tools, Xvfb, fontconfig, Python with PyGObject, and `qemu-aarch64` run on the host.

## Install on the phone and roll back

On the target, start Calls normally and finish any calls before preflight. Use the same candidate you tested. The following commands create a fresh root-owned staging directory. If transferring from a separate build host, obtain the expected hash from the build host's verified output and compare it on the target before installation.

```sh
expected=$(awk '$2 == "libmm.so" {print $1}' output/SHA256SUMS)
stage=$(sudo mktemp -d /run/gnome-calls-mm.XXXXXXXX)
sudo install -m 0644 deploy/deploy_plugin.py "$stage/deploy_plugin.py"
sudo install -m 0644 output/libmm.so "$stage/libmm.so"
sudo /usr/bin/python3 -IB "$stage/deploy_plugin.py" preflight \
    --candidate "$stage/libmm.so" --candidate-sha256 "$expected"
sudo /usr/bin/python3 -IB "$stage/deploy_plugin.py" install \
    --candidate "$stage/libmm.so" --candidate-sha256 "$expected"
```

The installer takes the package-manager locks, validates the installed Debian package, executable and original provider, checks for active calls, and saves an exact backup adjacent to the plugin. It replaces the plugin atomically, restarts the running Calls user service, then checks the loaded inode and the MM provider's interaction with the modem. A receipt records incomplete transactions for recovery. Re-run the same command after a recoverable interruption, or roll back from the same directory.

```sh
sudo /usr/bin/python3 -IB "$stage/deploy_plugin.py" rollback
```

The backup and receipt survive reboot. After reboot, stage the installer again in a new root-owned directory and run `rollback`. Use rollback before replacing or upgrading Debian's `gnome-calls` package. The tool checks the original package version and file hashes before touching a provider. The private-bus tests cover UI object lifetime and installation failure recovery. A real incoming call and two-way audio require a separate test on the phone.
