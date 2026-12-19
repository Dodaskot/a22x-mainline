#!/bin/sh
# Keeps the IMS interface a22x2 ready for VoLTE: up, with the address from the network's router advertisement, again
# after the modem has opened the IMS session anew (the module then changes the interface's alias).
last=
while :; do
	now=$(cat /sys/class/net/a22x2/ifalias 2>/dev/null)
	if [ -n "$now" ] && { [ "$now" != "$last" ] || ! ip -6 addr show dev a22x2 scope global | grep -q inet6; }; then
		[ "$now" != "$last" ] && ip -6 addr flush dev a22x2 scope global
		sh "${A22X_RUNTIME:?missing runtime}/lib/a22x-volte2/ims-up.sh" a22x2 && last=$now
	fi
	sleep 5
done
