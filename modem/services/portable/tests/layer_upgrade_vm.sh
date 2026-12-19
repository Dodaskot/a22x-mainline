#!/bin/dash
# SPDX-License-Identifier: GPL-2.0-or-later
# Single disposable networkless Debian ARM64 guest, synthetic state only.
set -eu
export LC_ALL=C DEBIAN_FRONTEND=noninteractive PATH=/usr/sbin:/usr/bin:/sbin:/bin
test "$0" = /lab/portable/tests/layer_upgrade_vm.sh
test "$(cat /proc/device-tree/model)" = linux,dummy-virt
test "$(cat /proc/1/comm)" = systemd
test "$(stat -f -c %T /)" = tmpfs
test "$(uname -m)" = aarch64
test "$(dpkg --print-architecture)" = arm64
test "$(ls /sys/class/net)" = lo
test "$(cat /lab/layers-only)" = 'Disposable package lifecycle'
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
test "$(readlink /etc/systemd/system/ModemManager.service)" = /dev/null
test "$(cat /var/lib/a22x-modem/attempts)" = 1
test "$(id -u a22x-test)" = 23456
test "$(id -g a22x-test)" = 23456
test "$(id -Gn a22x-test)" = a22x-phone
echo "LAYER_GUEST $(cat /etc/debian_version) $(uname -rm)"
cd /lab
sha256sum --check archives.sha256
test "$(sha256sum r2.deb | cut -d ' ' -f 1)" = 5130ae4bcbb866bacef9926d2aa1a2fa34f6900823920efe4ed7bdd1e58d62bc
systemctl is-active dbus.service
apt-get -y --no-install-recommends -o Acquire::Languages=none update >/lab/index.log 2>&1 || {
    tail -n 25 /lab/index.log
    exit 1
}
apt-get -y --no-install-recommends --no-remove install /lab/r2.deb >/lab/install.log 2>&1 || {
    tail -n 25 /lab/install.log
    exit 1
}
echo LAYER_APT_INITIAL
exec /usr/bin/python3 -IB /lab/portable/tests/layer_upgrade_vm.py
