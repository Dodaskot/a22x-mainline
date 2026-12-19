#!/bin/dash
# SPDX-License-Identifier: GPL-2.0-or-later
# Disposable offline QEMU virt guest only. Never invoke the adapter's service mode.
set -eu
export LC_ALL=C DEBIAN_FRONTEND=noninteractive PATH=/usr/sbin:/usr/bin:/sbin:/bin
test "$0" = /lab/ofono_native_apt_guest.sh
test "$(cat /proc/device-tree/model)" = linux,dummy-virt
test "$(cat /proc/1/comm)" = systemd
test "$(stat -f -c %T /)" = tmpfs
test "$(uname -m)" = aarch64
test "$(dpkg --print-architecture)" = arm64
test "$(ls /sys/class/net)" = lo
test "$(cat /lab/native-packages-only)" = 'Disposable standalone component test'
test "$(cat /etc/hostname)" = a22x-debian-lab
test "$(cat /etc/apt/sources.list)" = 'deb [arch=arm64 signed-by=/usr/share/keyrings/debian-archive-keyring.pgp] file:///debian trixie main'
test -z "$(ls -A /etc/apt/sources.list.d)"
sha256sum --check <<'PACKAGES'
8bd6da9d9924f2c49af78ff85bcc6fdabc9812b0a33496a8218a651a26ace980  /lab/component.deb
e23fe53bcf21dc9396ccc6780b24876ef0c65c21f6dcd3591ba2c83823291958  /lab/prerelease.deb
PACKAGES
echo "NATIVE_GUEST $(cat /etc/debian_version) $(uname -rm)"
systemctl is-active dbus.service
component=a22x-ofono-native
base=/usr/lib/$component
entry=$base/0.1.0/a22x-ofono-owner
docs=/usr/share/doc/$component
test ! -e "$base"
test ! -e /run/a22x-selected
test ! -e /etc/a22x
test ! -e /usr/lib/a22x
test ! -e /usr/lib/systemd/system/ModemManager.service
test ! -e /usr/lib/systemd/system/ofono.service
mkdir -m 700 /run/a22x-selected /etc/a22x
printf '%s\n' '{"mode":"standalone","ofono":false,"source":"boot"}' >/etc/a22x/runtime.json
chmod 600 /etc/a22x/runtime.json
printf '%s\n' 'synthetic v1 snapshot' >/run/a22x-selected/selection.json
state() {
    stat -c '%n %u %g %a %i %y %s' /etc/a22x/runtime.json /run/a22x-selected/selection.json
    sha256sum /etc/a22x/runtime.json /run/a22x-selected/selection.json
}
frozen=$(state)
idle() {
    test "$(state)" = "$frozen"
    test ! -e /usr/lib/a22x
    test ! -e /run/a22x-ofono-native
    test ! -e /var/lib/a22x-ofono-native
    test ! -e /run/a22x-selected/ofono.native
    test ! -e /run/a22x-selected/ofono.enabled
    test ! -e /run/a22x-selected/libexec
    for prefix in /usr/lib /etc /run; do
        test ! -e "$prefix/systemd/system/$component.service"
        test ! -e "$prefix/systemd/system/a22x-ofono.service"
    done
    test ! -e /usr/share/dbus-1/system.d/a22x-ofono-native.conf
    test ! -e /etc/dbus-1/system.d/a22x-ofono-native.conf
}
deb() {
    label=$1
    shift
    if apt-get -y --no-install-recommends "$@" >"/lab/$label.log" 2>&1; then
        echo NATIVE_APT_OK "$label"
    else
        tail -n 25 "/lab/$label.log"
        exit 1
    fi
    idle
}
provider() {
    busctl --system --no-pager call org.freedesktop.DBus /org/freedesktop/DBus \
        org.freedesktop.DBus "$1" s "$2"
}
verify_owner() {
    test "$(systemctl show --value --property=MainPID "$unit")" = "$pid"
    test "$(provider GetConnectionUnixProcessID "$well_known")" = "u $pid"
    test "$(provider GetNameOwner "$well_known")" = "$unique"
    test "$(provider NameHasOwner "$vacant")" = 'b false'
    test "$(systemctl show --value --property=NRestarts "$unit")" = 0
    echo NATIVE_OWNER "$role" "$pid" retained
}
install_candidate() {
    version=$1
    archive=$2
    stage=$3
    apt-get --simulate --no-download --no-install-recommends --no-remove install "$archive" >/lab/plan
    test "$(grep -c '^Inst ' /lab/plan)" = 1
    test "$(grep -c '^Conf ' /lab/plan)" = 1
    grep -Fqx "Conf $component ($version local-deb [arm64])" /lab/plan
    if grep -Eq '^(Remv |Purg )' /lab/plan; then exit 1; fi
    deb "$stage" --no-remove install "$archive"
    test "$(dpkg-query -W -f='${Version}' "$component")" = "$version"
    sha256sum --check <<'FILES'
ff9acf70f716cda1204d7ccd23c9450d58ee69869b9d47d95867b4d00821c023  /usr/lib/a22x-ofono-native/0.1.0/a22x-ofono-owner
3bb2e91529293ab9f676761c3241803c5d4335a289fecc8fa3b5926346ab3540  /usr/lib/a22x-ofono-native/0.1.0/component.json
3a097584073ccfebb67717ffc1ff57776eb6750ded3858d4953a119bfcb792c3  /usr/share/doc/a22x-ofono-native/examples/a22x-ofono-native.service.in
FILES
    test "$(stat -c '%a:%u:%g' "$entry")" = 755:0:0
    test "$(stat -c '%a:%u:%g' "$docs/examples/a22x-ofono-native.service.in")" = 644:0:0
    rc=0
    "$entry" >/lab/stdout 2>/lab/stderr || rc=$?
    test "$rc" = 1
    test ! -s /lab/stdout
    test "$(cat /lab/stderr)" = 'Error: Usage'
    test "$(wc -c </lab/stderr)" = 13
    idle
    echo NATIVE_LOADER_OK "$version"
}
remove_candidate() {
    deb "$1" purge "$component"
    test ! -e "$base"
    test ! -e "$docs"
}
deb index -o Acquire::Languages=none update
for well_known in org.ofono org.freedesktop.ModemManager1; do
    test "$(provider NameHasOwner "$well_known")" = 'b false'
done
install_candidate 0.1.0-1~debian13~rc1 /lab/prerelease.deb staged
install_candidate 0.1.0-1~debian13 /lab/component.deb upgraded
remove_candidate remove-update
install_candidate 0.1.0-1~debian13~rc1 /lab/prerelease.deb prior-restored
remove_candidate remove-prior
for well_known in org.ofono org.freedesktop.ModemManager1; do
    test "$(provider NameHasOwner "$well_known")" = 'b false'
done
echo NATIVE_ROLLBACK_OK
for role in ofono mm; do
    case "$role" in
      ofono) package=ofono; unit=ofono.service; well_known=org.ofono; vacant=org.freedesktop.ModemManager1 ;;
      mm) package=modemmanager; unit=ModemManager.service; well_known=org.freedesktop.ModemManager1; vacant=org.ofono ;;
    esac
    deb "stock-$role" --no-remove install "$package"
    systemctl start "$unit"
    pid=$(systemctl show --value --property=MainPID "$unit")
    test "$pid" -gt 1
    unique=$(provider GetNameOwner "$well_known")
    verify_owner
    install_candidate 0.1.0-1~debian13 /lab/component.deb "candidate-$role"
    verify_owner
    remove_candidate "purge-$role"
    verify_owner
    systemctl stop "$unit"
    deb "clean-$role" purge "$package"
    systemctl daemon-reload
    systemctl reload dbus.service
done
idle
echo NATIVE_STOCK_OK
echo LAB_OK
