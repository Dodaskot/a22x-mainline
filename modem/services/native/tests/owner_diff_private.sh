#!/bin/bash
# Non-root only. Never mount a host socket, profile, activation directory or device.
set -euo pipefail
ulimit -c 0
test "$(id -u)" -ne 0
cd -- "$(dirname -- "$0")/.."
tempdir="$(mktemp -d "${TMPDIR:-/tmp}/a22x-ofono-diff-XXXXXXXX")"
trap 'unlink "$tempdir/passwd"; unlink "$tempdir/group"; unlink "$tempdir/hosts"; unlink "$tempdir/machine-id"; rmdir "$tempdir"' EXIT
printf 'offline:x:%s:%s:test:/tmp:/bin/false\n' "$(id -u)" "$(id -g)" >"$tempdir/passwd"
printf 'offline:x:%s:\n' "$(id -g)" >"$tempdir/group"
printf '127.0.0.1 localhost\n' >"$tempdir/hosts"
printf '90909090909090909090909090909090\n' >"$tempdir/machine-id"
suite=tests/owner_diff.py
if [[ ${1:-} == --voice ]]; then
    suite=tests/owner_voice.py
    shift
elif [[ ${1:-} == --single-control ]]; then
    suite=tests/owner_single_control.py
    shift
elif [[ ${1:-} == --mm-pair ]]; then
    suite=tests/owner_mm_pair.py
    shift
fi
extra=()
if [[ -n ${CROSS_ROOT:-} ]]; then
    extra=(--ro-bind "$CROSS_ROOT" /sysroot --setenv A22X_REPLAY_QEMU_SYSROOT /sysroot)
fi
bwrap --clearenv --unshare-all --new-session --cap-drop ALL --die-with-parent \
    --setenv PATH /usr/bin --setenv HOME /tmp --setenv LANG C.UTF-8 --setenv USER offline \
    --setenv TZ UTC --setenv PYTHONDONTWRITEBYTECODE 1 --setenv TMPDIR /tmp \
    --setenv DBUS_SYSTEM_BUS_ADDRESS unix:path=/disabled \
    --setenv DBUS_SESSION_BUS_ADDRESS unix:path=/disabled \
    --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind "$tempdir" /etc --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run \
    --ro-bind "$(realpath ..)" /work/packaging/a22x --chdir /work/packaging/a22x/native \
    "${extra[@]}" -- /usr/bin/bash -euc '
python3 -IB -c "import socket;assert [i[1] for i in socket.if_nameindex()]==[\"lo\"]"
if [[ $1 == tests/owner_mm_pair.py || $1 == tests/owner_single_control.py ]]; then
    exec python3 -B "$@"
fi
exec python3 -B "$@" --tree /work \
    --daemon-sha256 9e1b2d009283456bd50120ca92bb722af12aef0479e0a1335ecf2d52ee29a1a9
' private "$suite" "$@"
