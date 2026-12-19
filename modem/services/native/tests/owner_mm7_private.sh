#!/bin/bash
# Non-root private MM/oFono lab. No selected or system endpoint may be supplied by a caller.
set -euo pipefail
ulimit -c 0
test "$(id -u)" -ne 0
test "$#" = 2
cd -- "$(dirname -- "$0")/.."
case "$PWD" in /home/*/packaging/a22x/native) ;; *) exit 2 ;; esac
export TMPDIR="$PWD/target/mm7/tmp"
mkdir -p "$TMPDIR"
in=target/mm7/inputs
case "$1" in
 x) owner=4f0f1f9df7ccf9390f2b7085598d7007f7fda3b2d55707dc150f336649417e0a
    mm=11df1a478a6f9373241dd00ba38b4673494727f2b91655ef120e9158531741df
    rel=release; extra=() ;;
 arm) owner=b95f639dde7d0e847d9199d9e3cb99806ca15b7d1872048265a67dfa7fb22975
      mm=30014477e006795246ed142cb7df880ac812349e317a89172df68663cfc62e4a
      rel=aarch64-unknown-linux-gnu/release
      extra=(--ro-bind "$CROSS_ROOT" /sysroot --setenv A22X_REPLAY_QEMU_SYSROOT /sysroot) ;;
 *) exit 2 ;;
esac
test "$(sha256sum "$in/mm-$1" | cut -d' ' -f1)" = "$mm"
n=/work/packaging/a22x/native
user=offline
uid="$(id -u)"
gid="$(id -g)"
case "$2" in
 owner_mm_pair|owner_single_control|owner_mm7|owner_mm7_guard)
    test "$(sha256sum "$in/owner-$1" | cut -d' ' -f1)" = "$owner"
    p=modem-userspace/root-usr/lib/a22x/lib/a22x-modem/a22x-ofono.py
    extra+=(--ro-bind "$PWD/$in" "$n/$in" --ro-bind "$PWD/../$p" "/work/packaging/a22x/$p")
    cmd=("tests/$2.py" --mm "$n/$in/mm-$1" --mm-sha256 "$mm" --owner "$n/$in/owner-$1"
         --owner-sha256 "$owner" --archive "$n/$in/ofono-2.19.tar.xz")
    ;;
 selected)
    # Negative admission control only. Inside the private user namespace the
    # fixture has a synthetic UID zero, no capabilities, and only the MM ELF.
    contract="$PWD/$in/mm-contract-76716e2.json"
    test "$(sha256sum "$contract" | cut -d' ' -f1)" = 72fc0068d254b9381833c4914fa81a16449cb4bef8942c9346733ea15539e0c3
    user=root; uid=0; gid=0
    extra+=(--unshare-user --disable-userns --uid 0 --gid 0
            --ro-bind "$PWD/mm-daemon/profile" "$n/mm-daemon/profile"
            --ro-bind "$PWD/mm-daemon/Cargo.toml" "$n/mm-daemon/Cargo.toml"
            --ro-bind "$PWD/mm-daemon/Cargo.lock" "$n/mm-daemon/Cargo.lock"
            --ro-bind "$PWD/$in/mm-$1" "$n/mm-daemon/target/$rel/a22x-modemd"
            --ro-bind "$contract" /fixture/mm-contract-76716e2.json)
    cmd=(mm-daemon/tests/selected.py --contract /fixture/mm-contract-76716e2.json)
    ;;
 *) exit 2 ;;
esac
D="$(mktemp -d "$TMPDIR/lab-XXXXXXXX")"
mkdir -p "$D/etc" "$D/tmp"
printf '%s:x:%s:%s:test:/home/offline:/bin/false\n' "$user" "$uid" "$gid" >"$D/etc/passwd"
printf '%s:x:%s:\n' "$user" "$gid" >"$D/etc/group"
printf '127.0.0.1 localhost\n' >"$D/etc/hosts"
printf '90909090909090909090909090909090\n' >"$D/etc/machine-id"
bwrap --clearenv --unshare-all --new-session --cap-drop ALL --die-with-parent \
    --setenv PATH /usr/bin --setenv HOME /home/offline --setenv LANG C.UTF-8 --setenv USER "$user" \
    --setenv TZ UTC --setenv PYTHONDONTWRITEBYTECODE 1 --setenv TMPDIR /home/offline/tmp \
    --setenv DBUS_SYSTEM_BUS_ADDRESS unix:path=/disabled --setenv DBUS_SESSION_BUS_ADDRESS unix:path=/disabled \
    --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind "$D/etc" /etc --dev /dev --proc /proc --tmpfs /tmp --tmpfs /run \
    --bind "$D/tmp" /home/offline/tmp --ro-bind "$PWD/tests" "$n/tests" \
    --ro-bind "$PWD/mm-daemon/tests" "$n/mm-daemon/tests" \
    --chdir "$n" "${extra[@]}" -- /usr/bin/bash -euc '
python3 -IB -c "import socket;assert [i[1] for i in socket.if_nameindex()]==[\"lo\"]"
exec python3 -B "$@"
' private "${cmd[@]}"
