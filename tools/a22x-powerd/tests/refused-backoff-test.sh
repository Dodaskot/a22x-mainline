#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-or-later
# A kernel that refuses every suspend (EBUSY): the attempts must get rarer, and
# a sleep that works, or the screen, starts the sequence over. No phone.
#   sh tests/refused-backoff-test.sh ./t2-powerd
set -eu
BIN=$(realpath "$1"); T=$(mktemp -d); trap 'kill $PID 2>/dev/null || true; rm -rf "$T"' EXIT INT TERM
R=$T/root
mkdir -p "$R/sys/class/drm/card1-DSI-1" "$R/sys/class/rtc/rtc0" "$R/sys/power/suspend_stats" "$R/sys/class/wakeup/wakeup0" "$R/sys/class/udc" "$R/proc/net" "$R/dev/input" "$T/hooks"
echo connected >"$R/sys/class/drm/card1-DSI-1/status"; echo Off >"$R/sys/class/drm/card1-DSI-1/dpms"
echo 7 >"$R/sys/power/wakeup_count"; echo s2idle >"$R/sys/power/mem_sleep"; : >"$R/sys/power/state"
echo 0 >"$R/sys/power/suspend_stats/success"; : >"$R/sys/class/rtc/rtc0/wakealarm"
echo MT662x >"$R/sys/class/wakeup/wakeup0/name"; echo 0 >"$R/sys/class/wakeup/wakeup0/event_count"
: >"$R/proc/net/tcp"; : >"$R/proc/net/tcp6"; : >"$R/proc/mounts"; : >"$R/proc/interrupts"
cat >"$T/shim.c" <<'C'
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
/* "mem" is refused as long as $REFUSE exists; the wakeup source counts one event */
ssize_t write(int fd, const void *b, size_t n)
{
	static ssize_t (*real)(int, const void *, size_t);
	static int events;
	if (!real)
		real = dlsym(RTLD_NEXT, "write");
	if (n == 3 && !memcmp(b, "mem", 3) && !access(getenv("REFUSE"), F_OK)) {
		FILE *f = fopen(getenv("EVENTS"), "w");
		if (f) { fprintf(f, "%d\n", ++events); fclose(f); }
		errno = EBUSY;
		return -1;
	}
	return real(fd, b, n);
}
C
cc -shared -fPIC -o "$T/shim.so" "$T/shim.c" -ldl
cat >"$T/conf" <<C
suspend_delay = 0
poll_ms = 100
connector = DSI-1
inhibit_on_nbd_root = no
power_key = no
dbus_modem = no
gpu_boost = no
battery = no
maintenance =
wake_grace_other = 1
backoff = 1, 3, 6
hooks_dir = $T/hooks
C
: >"$T/refuse"
REFUSE=$T/refuse EVENTS=$R/sys/class/wakeup/wakeup0/event_count LD_PRELOAD=$T/shim.so \
	"$BIN" -f -r "$R" -s "$T/sock" -c "$T/conf" >"$T/log" 2>&1 & PID=$!
n() { grep -c "$1" "$T/log" || true; }
sleep 14
kill -0 $PID || { cat "$T/log"; echo "FAIL: the daemon ended"; exit 1; }
refused=$(n 'suspend failed: Device or resource busy')
echo "refused attempts in 14 s: $refused"
# 1 s apart it would be 12 or more; with 1, 3, 6 s it is 4 (0, 1, 4, 10 s)
[ "$refused" -ge 3 ] && [ "$refused" -le 5 ] || { tail -5 "$T/log"; echo "FAIL: refused attempts do not get rarer"; exit 1; }
grep -q 'sources: MT662x' "$T/log" || { echo "FAIL: source"; exit 1; }
echo PASS
