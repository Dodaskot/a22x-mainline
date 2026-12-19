#!/bin/dash
# SPDX-License-Identifier: GPL-2.0-or-later
# Fixed regression fixture. Only the disposable, RAM-backed QEMU guest runs this.
# No interactive mode, host path overrides, import of device data or service masks.
set -eu
export LC_ALL=C DEBIAN_FRONTEND=noninteractive PATH=/usr/sbin:/usr/bin:/sbin:/bin
test "$0" = /lab/portable/tests/debian_apt_guest.sh
test "$(cat /proc/device-tree/model)" = linux,dummy-virt
test "$(cat /proc/1/comm)" = systemd
test "$(stat -f -c %T /)" = tmpfs
test "$(uname -m)" = aarch64
test "$(dpkg --print-architecture)" = arm64
test "$(ls /sys/class/net)" = lo
test "$(cat /lab/offline-packages-only)" = 'Synthetic arm64 userspace package test'
test "$(cat /etc/hostname)" = a22x-debian-lab
test "$(cat /etc/apt/sources.list)" = 'deb [arch=arm64 signed-by=/usr/share/keyrings/debian-archive-keyring.pgp] file:///debian trixie main'
test -z "$(ls -A /etc/apt/sources.list.d)"
sha256sum --check <<'PACKAGES'
6be604d327856054019a45c1896e79fc527acdb6a3e07de1adb0dbddbd0760cf  /lab/p1.deb
8abd6937a19fe8a426bd55928696d16effac264a5de4a71cd38c9031782f84dc  /lab/p0.deb
d3362e401bad0f4a575bd3e8e214aea2d31514c35af23ecae80dd770eda17c02  /lab/p4.deb
PACKAGES

echo "LAB_DEBIAN $(cat /etc/debian_version) $(uname -rm)"
systemctl is-active dbus.service
test ! -e /run/a22x
test ! -e /usr/lib/a22x
test ! -e /etc/a22x/runtime.json
test ! -e /usr/lib/systemd/system/a22x-modemd.service
test ! -e /usr/lib/systemd/system/ModemManager.service
test ! -e /usr/lib/systemd/system/ofono.service
apt_test() {
    label=$1
    shift
    echo LAB_APT_BEGIN "$label"
    if test "$1" = install; then
        set -- --no-remove "$@"
    fi
    if apt-get -y --no-install-recommends "$@" >"/lab/$label.log" 2>&1; then
        echo LAB_APT_END "$label"
    else
        tail -n 25 "/lab/$label.log"
        exit 1
    fi
}
observe() {
    python3 -IB /lab/portable/tests/debian_vm.py "$@"
}
base_pin=59369fd99b7f34bdea1031ba20739725ccc7e0dbc684b007b1db708dea1f6f5d
update_pin=12b453ca879b43e4a012036301110a2fabc834f73e28ae3210f3337e33851bb1
preference=/etc/a22x/runtime.json
next_boot() {
    python3 -IB /lab/portable/next_boot.py --boot-sha256 "$base_pin" "$@"
}
digest() {
    sha256sum "$1" | cut -d ' ' -f 1
}
fixture_state() (
    cd /var/lib/a22x-modem
    test "$(cat attempts)" = 1
    set -- attempts inbox outbox unread settings history sim network policy service connection
    stat -c '%n %u %g %a %i %y %s' -- "$@"
    sha256sum -- "$@"
)
apply_plan() {
    next_boot apply --plan-sha256 "$(digest "$1")" <"$1"
}
undo_plan() {
    next_boot restore --dry-run --plan-sha256 "$(digest "$1")" <"$1" >"$1.undo"
    apply_plan "$1.undo"
}
test_start() {
    observe choose "$1"
    systemctl start a22x-lab-holder.service
    observe verify "$1"
}
apt_test index -o Acquire::Languages=none update
fixture_state >/lab/preinstall.state
apt_test base install /lab/p1.deb
fixture_state >/lab/installed.state
test "$(digest /lab/preinstall.state)" = "$(digest /lab/installed.state)"
echo LAB_APT_INSTALL_OK
dpkg-query -W a22x-modem-userspace
test ! -e /etc/a22x/runtime.json
test ! -e /run/a22x-selected
test ! -e /usr/lib/systemd/system/a22x-modemd.service
test ! -e /usr/share/dbus-1/system.d/a22x-modemd.conf
test ! -e /usr/lib/systemd/system/ModemManager.service
test ! -e /usr/lib/systemd/system/ofono.service
cp /lab/holder.service /run/systemd/system/a22x-lab-holder.service
systemctl daemon-reload
observe setup
observe stage boot
test_start boot
next_boot inspect
next_boot boot --dry-run --ofono yes --previous absent >/lab/default.plan
test ! -e "$preference"
apply_plan /lab/default.plan
test -f "$preference"
undo_plan /lab/default.plan
test ! -e "$preference"
observe verify boot
echo LAB_RESTORED_ABSENCE
next_boot package --dry-run --ofono yes --previous absent --fallback refuse \
    --version 0.2.0 --manifest-sha256 "$base_pin" >/lab/base.plan
apply_plan /lab/base.plan
approved=$(digest "$preference")
observe verify boot
systemctl stop a22x-lab-holder.service
observe stage base
test_start base
file=/lab/inactive/etc/a22x/runtime.json
prior=$(sha256sum "$file")
mkdir -p /lab/empty-index/partial /lab/empty-sources
: >/lab/no-mirror.list
rc=0
apt-get -y --no-install-recommends --no-remove -o Dir::Etc::sourcelist=/lab/no-mirror.list \
    -o Dir::Etc::sourceparts=/lab/empty-sources -o Dir::State::lists=/lab/empty-index \
    install /lab/p4.deb >/lab/unavailable.log 2>&1 || rc=$?
tail -n 8 /lab/unavailable.log
test "$rc" = 100
grep -q python3-phonenumbers /lab/unavailable.log
test "$(sha256sum "$file")" = "$prior"
test "$(digest "$preference")" = "$approved"
test "$(dpkg-query -W -f='${Version}' a22x-modem-userspace)" = '0.2.0-3~debian13'
observe verify base
echo LAB_FAILED_UPDATE_PRESERVED
apt-get --simulate --no-install-recommends --no-remove install /lab/p4.deb >/lab/activation.plan
python3 -IB /lab/portable/apt_plan.py 0.2.0+fd128e7.1 </lab/activation.plan
next_boot boot --dry-run --ofono yes --previous "$approved" >/lab/safe.plan
apply_plan /lab/safe.plan
safe=$(digest "$preference")
observe verify base
observe stage boot
apt_test update install /lab/p4.deb
test "$(dpkg-query -W -f='${Version}' a22x-modem-userspace)" = '0.2.0+fd128e7.1-4~debian13'
test "$(digest "$preference")" = "$safe"
observe verify base
python3 -IB /lab/portable/tests/debian_requirements.py /usr/lib/a22x 12b453ca879b43e4a012036301110a2fabc834f73e28ae3210f3337e33851bb1
/bin/dash /lab/portable/tests/debian_coreutils.sh
next_boot package --dry-run --ofono yes --previous "$safe" --fallback refuse \
    --version 0.2.0+fd128e7.1 --manifest-sha256 "$update_pin" >/lab/update.plan
apply_plan /lab/update.plan
observe verify base
observe stage update
systemctl stop a22x-lab-holder.service
test_start update
echo LAB_APT_UPGRADE_OK
undo_plan /lab/update.plan
test "$(digest "$preference")" = "$safe"
observe verify update
echo LAB_RESTORED_BYTES
observe stage boot
systemctl stop a22x-lab-holder.service
test_start boot
apt_test rollback purge a22x-modem-userspace
test ! -e /usr/lib/a22x
observe verify boot
apt-get --simulate --no-install-recommends --no-remove install /lab/p0.deb >/lab/alone.plan
python3 -IB /lab/portable/apt_plan.py 0.2.0 --candidate-only </lab/alone.plan
apt_test reinstall install /lab/p0.deb
test "$(dpkg-query -W -f='${Version}' a22x-modem-userspace)" = '0.2.0-4~debian13'
python3 -IB /lab/portable/tests/debian_requirements.py /usr/lib/a22x 59369fd99b7f34bdea1031ba20739725ccc7e0dbc684b007b1db708dea1f6f5d
observe verify boot
apt_test purge-base purge a22x-modem-userspace
test ! -e /usr/lib/a22x
observe verify boot
echo LAB_APT_ROLLBACK_OK
for role in ofono mm; do
    case "$role" in
      ofono) package=ofono; unit=ofono.service ;;
      mm) package=modemmanager; unit=ModemManager.service ;;
    esac
    apt_test "stock-$role" install "$package"
    systemctl start "$unit"
    observe conflict "$role"
    apt_test "candidate-$role" install /lab/p4.deb
    observe conflict "$role"
    if next_boot package --dry-run --ofono yes --previous "$safe" --fallback refuse \
        --version 0.2.0+fd128e7.1 --manifest-sha256 "$update_pin" 2>"/lab/$role.refusal"; then
        exit 1
    fi
    grep -q '^REFUSED stock-' "/lab/$role.refusal"
    test "$(digest "$preference")" = "$safe"
    observe verify boot
    apt_test "purge-$role" purge a22x-modem-userspace
    observe conflict "$role"
    systemctl stop "$unit"
    apt_test "clean-$role" purge "$package"
    systemctl daemon-reload
    systemctl reload dbus.service
done
observe verify boot
systemctl stop a22x-lab-holder.service
fixture_state >/lab/final.state
test "$(digest /lab/preinstall.state)" = "$(digest /lab/final.state)"
echo LAB_ACTIVE_STATE_VERIFIED_11
echo LAB_APT_CONFLICTS_OK
echo LAB_OK
