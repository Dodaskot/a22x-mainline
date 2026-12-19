#!/bin/dash
# SPDX-License-Identifier: GPL-2.0-or-later
# Offline QEMU virt guest only. No native service invocation or radio access.
set -eu
export LC_ALL=C DEBIAN_FRONTEND=noninteractive PATH=/usr/sbin:/usr/bin:/sbin:/bin
test "$0" = /lab/portable/tests/integrated_apt_guest.sh
test "$(cat /proc/device-tree/model)" = linux,dummy-virt
test "$(cat /proc/1/comm)" = systemd
test "$(stat -f -c %T /)" = tmpfs
test "$(uname -m)" = aarch64
test "$(dpkg --print-architecture)" = arm64
test "$(ls /sys/class/net)" = lo
test "$(cat /lab/integrated-only)" = 'Disposable dual-source component test'
test "$(cat /etc/hostname)" = a22x-debian-lab
test "$(cat /etc/apt/sources.list)" = 'deb [arch=arm64 signed-by=/usr/share/keyrings/debian-archive-keyring.pgp] file:///debian trixie main'
test -z "$(ls -A /etc/apt/sources.list.d)"
test ! -e /run/a22x
test ! -e /run/a22x-selected
test ! -e /usr/lib/a22x
test ! -e /etc/a22x/runtime.json
test ! -e /usr/lib/systemd/system/a22x-modemd.service
test ! -e /usr/lib/systemd/system/ModemManager.service
test ! -e /usr/lib/systemd/system/ofono.service
test "$(cat /var/lib/a22x-modem/attempts)" = 1
echo "INTEGRATED_GUEST $(cat /etc/debian_version) $(uname -rm)"
cd /lab
sha256sum --check archives.sha256
test "$(sha256sum base.deb | cut -d ' ' -f 1)" = 1a5192c13c922cedfeaffd545ffa4885498538655641c448a91ab558094358af
systemctl is-active dbus.service
apt_step() {
    label=$1
    shift
    if apt-get -y --no-install-recommends "$@" >"/lab/$label.log" 2>&1; then
        echo INTEGRATED_APT_OK "$label"
    else
        tail -n 25 "/lab/$label.log"
        exit 1
    fi
}
apt_step index -o Acquire::Languages=none update
apt_step base --no-remove install /lab/base.deb
test "$(dpkg-query -W -f='${Version}' a22x-modem-userspace)" = '0.2.1-4~debian13'
python3 -IB /lab/portable/tests/integrated_vm.py
echo LAB_OK
