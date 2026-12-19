#!/bin/sh
# SPDX-License-Identifier: MIT
# CI-only: build and install-test the A22x packages natively inside the target distro container.
# /src is mounted read-only, /out is the artifact directory.
set -eu
[ "${A22X_BUILD_CONTAINER:-0}" = 1 ] && [ -f /.dockerenv ] && [ "$(id -u)" -eq 0 ] || {
    echo "Runs only in the CI build container." >&2; exit 2; }
target=${1:?usage: container-build.sh TARGET}
[ "$(uname -m)" = aarch64 ] || { echo "arm64 targets only" >&2; exit 2; }
. /etc/os-release
src=/src/packaging/a22x/modem-userspace
ver=$(cat "$src/VERSION")
portable=/src/packaging/a22x/portable
work=/build/a22x; rm -rf "$work"; mkdir -p "$work" "/out/$target"
case "$ID" in
debian|ubuntu|mobian)
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq -o Acquire::Retries=3
    apt-get install -y --no-install-recommends build-essential pkg-config libpipewire-0.3-dev libasound2-dev \
        libsamplerate0-dev dpkg-dev python3 ca-certificates file
    fam=deb ;;
fedora)
    dnf -y install gcc make pkgconf-pkg-config pipewire-devel alsa-lib-devel libsamplerate-devel rpm-build python3 file
    fam=rpm ;;
arch|archarm|manjaro|manjaro-arm)
    pacman-key --init >/dev/null 2>&1 || true
    pacman-key --populate archlinuxarm >/dev/null 2>&1 || true
    [ "$ID" = arch ] || pacman-key --populate manjaro manjaro-arm >/dev/null 2>&1 || true
    sed -i 's/^#\?DisableSandbox.*//; /^\[options\]/a DisableSandbox' /etc/pacman.conf 2>/dev/null || true
    pacman -Syu --noconfirm --needed base-devel pipewire alsa-lib libsamplerate sbc python python-gobject file
    fam=pacman ;;
*) echo "unsupported $ID" >&2; exit 2 ;;
esac

# 1. stage the tree and compile the HFP bridge against this distro's libraries
stage=$work/stage; mkdir -p "$stage/usr/share" "$stage/usr/lib"
cp -a "$src/root-usr/share/doc" "$stage/usr/share/"
b=$work
cc -std=gnu11 -O2 -Wall -Wextra -Werror -D_FORTIFY_SOURCE=2 -fstack-protector-strong -fPIE -pie \
   $(pkg-config --cflags libpipewire-0.3 alsa samplerate) "$src"/hfp-bridge/*.c -o "$b/a22x-hfp-bridge" \
   $(pkg-config --libs libpipewire-0.3 alsa samplerate) -lm -ldl -lpthread
# Seal the final bytes once. Neither the packaging tools nor a running update
# may rewrite a selected helper or register a competing system service.
strip --strip-unneeded "$b/a22x-hfp-bridge"
manifest=$(python3 -IB "$portable/payload.py" package "$src/root-usr/lib/a22x" \
    "$stage/usr/lib/a22x" "$ver" "$b/a22x-hfp-bridge")
find "$stage" -type d -exec chmod 755 {} +

# 2. native package
case "$fam" in
deb)
    distro="$ID$VERSION_ID"
    name=$(python3 -IB "$portable/debian_package.py" control "$stage" "$manifest" "$distro")
    pkg="/out/$target/$name"
    dpkg-deb --root-owner-group -Zxz --build "$stage" "$pkg"
    dpkg-deb --raw-extract "$pkg" "$work/review"
    python3 -IB "$portable/debian_package.py" verify "$work/review" "$manifest" "$distro"
    if [ "$distro" = debian13 ]; then
        LC_ALL=C apt-get --simulate --no-install-recommends --no-remove install "$pkg" > "$work/apt.plan"
        python3 -IB "$portable/apt_plan.py" "$ver" < "$work/apt.plan"
        python3 -IB "$portable/tests/test_debian_plan.py"
        python3 -IB "$portable/tests/test_next_boot.py"
    fi
    apt-get install -y --no-install-recommends --no-remove "$pkg"
    if [ "$distro" = debian13 ]; then
        python3 -IB "$portable/tests/debian_requirements.py" /usr/lib/a22x "$manifest"
    fi
    /bin/dash "$portable/tests/debian_coreutils.sh"
    python3 -IB "$portable/tests/test_debian_update.py" ;;
rpm)
    top=$work/rpm; mkdir -p "$top/SOURCES" "$top/SPECS"
    tar -C "$stage" -cJf "$top/SOURCES/tree.tar.xz" usr
    sed "s/@VERSION@/$ver/" /src/packaging/a22x/modem-userspace/a22x-modem-userspace.spec.in > "$top/SPECS/a22x.spec"
    rpmbuild -bb --define "_topdir $top" "$top/SPECS/a22x.spec"
    pkg=$(ls "$top"/RPMS/aarch64/*.rpm); cp "$pkg" "/out/$target/"
    dnf -y install "$pkg" ;;
pacman)
    useradd -m builder 2>/dev/null || true
    bd=$work/pkg; mkdir -p "$bd"; tar -C "$stage" -cJf "$bd/tree.tar.xz" usr
    sum=$(sha256sum "$bd/tree.tar.xz" | cut -d' ' -f1)
    sed -e "s/@VERSION@/$ver/" -e "s/@SHA256@/$sum/" /src/packaging/a22x/modem-userspace/PKGBUILD.in > "$bd/PKGBUILD"
    chown -R builder "$bd"
    su builder -c "cd '$bd' && makepkg -f --nodeps --noconfirm"
    pkg=$(ls "$bd"/*.pkg.tar.*); cp "$pkg" "/out/$target/"
    pacman -U --noconfirm "$pkg" ;;
esac

# 3. installed-system checks
root=/usr/lib/a22x
python3 -IB "$portable/payload.py" verify "$root" "$manifest"
python3 -IB "$portable/test_installed.py" "$root" "$manifest"
python3 -IB -c "import gi; gi.require_version('Gio','2.0'); from gi.repository import Gio, GLib; print('gi ok')"
ldd "$root/libexec/a22x-hfp/a22x-hfp-bridge" > "$work/ldd"
if grep 'not found' "$work/ldd"; then exit 1; fi
for f in /usr/lib/systemd/system/a22x-* /usr/lib/systemd/system/ModemManager.service.d/50-a22x-modemd.conf \
         /usr/share/dbus-1/system.d/a22x-ofono.conf /usr/share/dbus-1/system.d/a22x-modemd.conf; do
    if [ -e "$f" ] || [ -L "$f" ]; then echo "unexpected active integration $f" >&2; exit 1; fi
done
printf '%s\n' "$manifest" > "/out/$target/runtime.sha256"
(cd "/out/$target" && sha256sum * > SHA256SUMS)
echo "OK $target $(ls /out/$target | grep -v SHA256SUMS)"
