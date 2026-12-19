#!/bin/sh
# Power-off charging, as in the a22x repository: with "on" in /etc/a22x/charger-mode, BOOT's /init shows the charging
# screen when the bootloader starts the phone in its charging mode (switched off, cable attached).
# A restart sometimes lands in that mode by mistake, so "off" is written for restarts only: the system then starts.
F=/etc/a22x/charger-mode
w(){ [ "$(cat $F 2>/dev/null)" = "$1" ] && return; mkdir -p /etc/a22x; printf '%s\n' "$1" > $F.new && chmod 644 $F.new && sync $F.new && mv $F.new $F && sync -f $F; }
case "$1" in
start) w on ;;
stop) if systemctl list-jobs --no-legend 2>/dev/null | grep -q ' reboot.target .*start'; then w off; else w on; fi ;;
esac
