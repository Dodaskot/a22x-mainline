#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# Sound keeps the phone awake, and only sound: a Bluetooth controller whose
# packet count a stand-in moves, a PCM in /proc/asound, a logind inhibitor.
#   sh tests/sound-hold-test.sh ./t2-powerd        no phone, no suspend
set -eu
BIN=$(realpath "$1"); T=$(mktemp -d); PID=; trap 'kill $PID 2>/dev/null || true; rm -rf "$T"' EXIT INT TERM
R=$T/root; PCM=$R/proc/asound/card0/pcm0p/sub0/status
mkdir -p "$R/sys/class/drm/card1-DSI-1" "$R/sys/class/rtc/rtc0" "$R/sys/power/suspend_stats" "$R/sys/class/wakeup" "$R/sys/class/udc" "$R/proc/net" "$R/dev/input" "$T/hooks" "${PCM%/*}" "$R/run/systemd/inhibit"
echo connected >"$R/sys/class/drm/card1-DSI-1/status"; echo Off >"$R/sys/class/drm/card1-DSI-1/dpms"
echo 7 >"$R/sys/power/wakeup_count"; echo s2idle >"$R/sys/power/mem_sleep"; : >"$R/sys/power/state"
echo 0 >"$R/sys/power/suspend_stats/success"; : >"$R/sys/class/rtc/rtc0/wakealarm"; echo closed >"$PCM"
: >"$R/proc/net/tcp"; : >"$R/proc/net/tcp6"; : >"$R/proc/mounts"; : >"$R/proc/interrupts"
cat >"$T/shim.c" <<'C'
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
/* $BT_RATE holds packets per second; no file = the adapter is off or gone */
static int hci = -1;
int socket(int d, int t, int p)
{
	if (d == AF_BLUETOOTH)
		return hci = open("/dev/null", O_RDONLY | O_CLOEXEC);
	return syscall(SYS_socket, d, t, p);
}
int ioctl(int fd, unsigned long req, ...)
{
	static double last, count = 1000;
	double now, rate = -1;
	struct timespec ts;
	uint32_t n;
	va_list ap;
	char *arg;
	FILE *f;

	va_start(ap, req);
	arg = va_arg(ap, char *);
	va_end(ap);
	if (fd != hci || hci < 0)
		return syscall(SYS_ioctl, fd, req, arg);
	f = fopen(getenv("BT_RATE"), "r");
	if (f) {
		if (fscanf(f, "%lf", &rate) != 1)
			rate = 0;
		fclose(f);
	}
	if (rate < 0 || *(uint16_t *)arg) {
		errno = ENODEV;
		return -1;
	}
	clock_gettime(CLOCK_MONOTONIC, &ts);
	now = ts.tv_sec + ts.tv_nsec / 1e9;
	if (last)
		count += rate * (now - last);
	last = now;
	n = count;
	memcpy(arg + 68, &n, 4);	/* stat.acl_tx */
	return 0;
}
C
${CC:-cc} -shared -fPIC -o "$T/shim.so" "$T/shim.c"
cat >"$T/conf" <<C
suspend_delay = 4
connector = DSI-1
inhibit_on_nbd_root = no
power_key = no
dbus_modem = no
gpu_boost = no
battery = no
maintenance =
wake_grace_other = 1
backoff = 1
hooks_dir = $T/hooks
C
n() { grep -c 'suspend (no RTC alarm)' "$T/log" || true; }
bad=0
awake() { b=$(n); sleep 6; if [ "$(n)" = "$b" ]; then echo "ok   awake:  $1"; else echo "FAIL slept:  $1"; bad=1; fi; }
asleep() { b=$(n); sleep 5; if [ "$(n)" -gt "$b" ]; then echo "ok   sleeps: $1"; else echo "FAIL awake:  $1"; bad=1; fi; }
echo 43 >"$T/rate"
BT_RATE=$T/rate LD_PRELOAD=$T/shim.so "$BIN" -f -d -r "$R" -s "$T/sock" -c "$T/conf" >"$T/log" 2>&1 & PID=$!
sleep 3
awake "music over Bluetooth from before the screen went off"
grep -q 'not sleeping: sound over Bluetooth' "$T/log" || { echo "FAIL reason"; bad=1; }
echo 0 >"$T/rate"; asleep "a pause, or the player ended or crashed"
echo 3 >"$T/rate"; asleep "buttons, volume and battery reports only"
echo 60 >"$T/rate"; sleep 3; awake "music again"
rm "$T/rate"; asleep "headset and adapter gone"
echo 43 >"$T/rate"; sleep 3; awake "adapter back, music"
echo 0 >"$T/rate"; echo "state: RUNNING" >"$PCM"; sleep 2; awake "speaker or wire (as before)"
echo closed >"$PCM"; asleep "speaker sink suspended"
printf 'WHAT=sleep:idle\nMODE=block\n' >"$R/run/systemd/inhibit/1"; sleep 1; awake "a call: logind inhibitor (as before)"
rm "$R/run/systemd/inhibit/1"; asleep "the call ended"
kill -0 $PID || { echo "FAIL the daemon ended"; bad=1; }
[ $bad = 0 ] && echo PASS || { tail -20 "$T/log"; exit 1; }
