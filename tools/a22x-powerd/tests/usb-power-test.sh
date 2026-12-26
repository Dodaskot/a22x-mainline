#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# A USB host holds the phone awake only while the port has power, and a dark phone that stays awake says why. No phone.
#   sh tests/usb-power-test.sh ./t2-powerd        about 60 s
set -eu
BIN=$(realpath "$1"); T=$(mktemp -d); PID=; trap 'kill $PID 2>/dev/null || true; rm -rf "$T"' EXIT INT TERM
R=$T/root; P=$R/sys/class/power_supply; U=$R/sys/class/udc/some-controller/state; DPMS=$R/sys/class/drm/card1-DSI-1/dpms
mkdir -p "${DPMS%/*}" "$R/sys/class/rtc/rtc0" "$R/sys/power/suspend_stats" "$R/sys/class/wakeup" "${U%/*}" "$R/proc/net" "$R/dev/input" "$T/hooks" "$P"
echo connected >"${DPMS%/*}/status"; echo On >"$DPMS"; echo 7 >"$R/sys/power/wakeup_count"; echo s2idle >"$R/sys/power/mem_sleep"
: >"$R/sys/power/state"; echo 0 >"$R/sys/power/suspend_stats/success"; : >"$R/sys/class/rtc/rtc0/wakealarm"
: >"$R/proc/net/tcp"; : >"$R/proc/net/tcp6"; : >"$R/proc/mounts"; : >"$R/proc/interrupts"
cat >"$T/conf" <<C
suspend_delay = 0
awake_log = 2
poll_ms = 100
connector = DSI-1
inhibit_on_nbd_root = no
power_key = no
dbus_modem = no
gpu_boost = no
battery = no
maintenance =
wake_grace_other = 0
backoff = 0
hooks_dir = $T/hooks
dry_run = yes
C
supply() { mkdir -p "$P/$1"; echo "$2" >"$P/$1/type"; [ -z "$3" ] || echo "$3" >"$P/$1/online"; }
start() { "$BIN" -f -r "$R" -s "$T/sock" -c "$T/conf" >"$T/log" 2>&1 & PID=$!; sleep 0.5; }
stop() { kill $PID 2>/dev/null || true; wait $PID 2>/dev/null || true; echo On >"$DPMS"; }
n() { grep -c "$1" "$T/log" || true; }
sleeps() { n 'dry run: not writing'; }
die() { cat "$T/log"; echo "FAIL: $*"; exit 1; }
HOST='screen off, awake for .*: USB host connected'
# case NAME EXPECTED(sleeps|awake): the present state with the screen off for 4 s
case_() {
	start; echo Off >"$DPMS"; sleep 4
	kill -0 $PID || die "$1: the daemon ended"
	if [ "$2" = sleeps ]; then [ "$(sleeps)" -ge 1 ] || die "$1: no sleep"; [ "$(n "$HOST")" = 0 ] || die "$1: a host is claimed"
	else [ "$(sleeps)" = 0 ] || die "$1: slept"; [ "$(n "$HOST")" = 1 ] || die "$1: the reason is in the log $(n "$HOST") times, not once"; fi
	stop; echo "ok: $1"
}

supply battery Battery ""; supply chg.5 USB 1; supply tcpm-source USB 1
echo configured >"$U"; case_ "computer, charging" awake
echo Discharging >"$P/battery/status"; case_ "computer that does not charge (port has power)" awake
echo 0 >"$P/chg.5/online"; case_ "one of two USB supplies still has power" awake
echo 0 >"$P/tcpm-source/online"; case_ "cable pulled, the controller did not notice" sleeps
echo "not attached" >"$U"; echo 1 >"$P/chg.5/online"; case_ "wall charger" sleeps
echo configured >"$U"; rm "$P/chg.5/online" "$P/tcpm-source/online"; case_ "USB supplies that cannot be read: as before" awake
rm -r "$P/chg.5" "$P/tcpm-source"; supply ac Mains 0; case_ "no USB supply, another board: as before" awake

# pulled and plugged in again while the daemon runs
supply other-name USB_C 1; start; echo Off >"$DPMS"; sleep 3
[ "$(sleeps)" = 0 ] || die "slept at the computer"
echo 0 >"$P/other-name/online"; sleep 3.5; a=$(sleeps); [ "$a" -ge 1 ] || die "pulled: no sleep"
echo 1 >"$P/other-name/online"; sleep 2.5; b=$(sleeps); sleep 4; [ "$(sleeps)" = "$b" ] || die "plugged in again: still sleeps"
[ "$(n "$HOST")" = 2 ] || die "one line before and one after the sleep expected: $(n "$HOST")"
stop; echo "ok: pulled and plugged in again"

# two reasons in one dark time: a line for each; the screen starts it over
start; echo Off >"$DPMS"; sleep 3
printf '  sl  local_address rem_address   st\n   0: 0100007F:0016 0100007F:C000 01 0\n' >"$R/proc/net/tcp"; sleep 1.5
[ "$(n "$HOST")" = 1 ] && [ "$(n 'awake for .*: SSH session')" = 1 ] || die "two reasons"
: >"$R/proc/net/tcp"; sleep 1; [ "$(n "$HOST")" = 1 ] || die "a reason came twice"
echo On >"$DPMS"; sleep 1; echo Off >"$DPMS"; sleep 3; [ "$(n "$HOST")" = 2 ] || die "after the screen: no new line"
stop; echo "ok: once for each reason"
echo PASS
