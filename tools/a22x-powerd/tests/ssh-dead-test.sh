#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# An SSH session holds the phone awake only while it can be alive: not over a cable without power, not on an address that
# is gone, not when nobody answers. No phone.   sh tests/ssh-dead-test.sh ./t2-powerd     about 70 s, a dynamic host build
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
start() { LD_PRELOAD=$T/shim.so "$BIN" -f -r "$R" -s "$T/sock" -c "$T/conf" >"$T/log" 2>&1 & PID=$!; sleep 0.5; }
stop() { kill $PID 2>/dev/null || true; wait $PID 2>/dev/null || true; echo On >"$DPMS"; }
n() { grep -c "$1" "$T/log" || true; }
sleeps() { n 'dry run: not writing'; }
die() { cat "$T/log"; echo "FAIL: $*"; exit 1; }
HOST='screen off, awake for .*: SSH session'
# case NAME EXPECTED(sleeps|awake): the present state with the screen off for 4 s
case_() {
	start; echo Off >"$DPMS"; sleep 4
	kill -0 $PID || die "$1: the daemon ended"
	if [ "$2" = sleeps ]; then [ "$(sleeps)" -ge 1 ] || die "$1: no sleep"; [ "$(n "$HOST")" = 0 ] || die "$1: a session is claimed"
	else [ "$(sleeps)" = 0 ] || die "$1: slept"; [ "$(n "$HOST")" = 1 ] || die "$1: the reason is in the log $(n "$HOST") times, not once"; fi
	stop; echo "ok: $1"
}

cat >"$T/shim.c" <<'C'
#include <arpa/inet.h>
#include <ifaddrs.h>
/* the cable (its name says nothing) and Wi-Fi, each with IPv4 and IPv6 */
static struct sockaddr_in a4[2]; static struct sockaddr_in6 a6[2]; static struct ifaddrs l[4];
int getifaddrs(struct ifaddrs **p)
{
	static const char *v4[] = { "10.1.2.3", "192.168.5.9" }, *v6[] = { "fe80::1", "2001:db8::9" };
	static char *n[] = { "cable7", "wlan0" };
	for (int i = 0; i < 2; i++) {
		a4[i].sin_family = AF_INET; inet_pton(AF_INET, v4[i], &a4[i].sin_addr);
		a6[i].sin6_family = AF_INET6; inet_pton(AF_INET6, v6[i], &a6[i].sin6_addr);
		l[2 * i] = (struct ifaddrs){ .ifa_name = n[i], .ifa_addr = (struct sockaddr *)&a4[i], .ifa_next = &l[2 * i + 1] };
		l[2 * i + 1] = (struct ifaddrs){ .ifa_name = n[i], .ifa_addr = (struct sockaddr *)&a6[i], .ifa_next = i ? 0 : &l[2] };
	}
	*p = l; return 0;
}
void freeifaddrs(struct ifaddrs *p) { (void)p; }
C
cc -shared -fPIC -o "$T/shim.so" "$T/shim.c"
mkdir -p "$R/sys/class/net/cable7" "$R/sys/class/net/wlan0"
printf 'DEVTYPE=gadget\nINTERFACE=cable7\nIFINDEX=5\n' >"$R/sys/class/net/cable7/uevent"; printf 'DEVTYPE=wlan\nINTERFACE=wlan0\nIFINDEX=7\n' >"$R/sys/class/net/wlan0/uevent"
# session FILE LOCAL [REPEATS PROBES [STATE PORT]]: a line as the kernel prints it (net/ipv4/tcp_ipv4.c)
session() {
	: >"$R/proc/net/tcp"; : >"$R/proc/net/tcp6"
	printf '  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: %s:%s 0105A8C0:C350 %s 00000000:00000000 02:000A7DCE %08X     0        %d 12345 2 0000000000000000 20 4 30 10 -1\n' \
		"$2" "${6:-0016}" "${5:-01}" "${3:-0}" "${4:-0}" >"$R/proc/net/$1"
}
CABLE=0302010A WIFI=0905A8C0 GONE=0A05A8C0 CABLE6=000080FE000000000000000001000000 WIFI6=B80D0120000000000000000009000000
MAPPED=0000000000000000FFFF0000
echo "not attached" >"$U"; supply chg.5 USB 1
session tcp $CABLE; case_ "cable with power" awake
echo 0 >"$P/chg.5/online"; case_ "cable pulled" sleeps
session tcp6 $CABLE6; case_ "cable pulled, IPv6" sleeps
session tcp6 $MAPPED$CABLE; case_ "cable pulled, IPv4 on a socket for both" sleeps
session tcp $WIFI; case_ "Wi-Fi" awake
session tcp6 $WIFI6; case_ "Wi-Fi, IPv6" awake
session tcp6 $MAPPED$WIFI 3 1; case_ "Wi-Fi, a few repeats" awake
session tcp $WIFI 10 0; case_ "Wi-Fi, nobody answers data" sleeps
session tcp $WIFI 0 2; case_ "Wi-Fi, nobody answers keep-alives" sleeps
session tcp $GONE; case_ "an address that no interface has" sleeps
session tcp $WIFI 0 0 06; case_ "a session that has ended" sleeps
session tcp $WIFI 0 0 01 01BB; case_ "another service" sleeps
rm -r "$P/chg.5"; session tcp $CABLE; case_ "power unknown, another board: as before" awake
echo PASS
