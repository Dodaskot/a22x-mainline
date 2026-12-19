#!/bin/sh
# Runs on the phone for the whole boot: turns the modem's network interface into the phone's internet connection.
# Inbound connections from the mobile network are closed first; without that rule the interface is not used.
umask 077; D=a22x0; A=/sys/class/net/$D/ifalias; O=/run/a22x-internet.txt; : > $O; n=0
log(){ echo "$(cut -d' ' -f1 /proc/uptime) $*" >> $O; }
fw(){ ip6tables -C INPUT -i $D -j A22XIN 2>/dev/null && return 0
  ip6tables -N A22XIN 2>/dev/null; ip6tables -F A22XIN
  ip6tables -A A22XIN -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT && ip6tables -A A22XIN -p icmpv6 -j ACCEPT &&
  ip6tables -A A22XIN -j DROP && ip6tables -I FORWARD -i $D -j DROP && ip6tables -I FORWARD -o $D -j DROP &&
  iptables -I INPUT -i $D -j DROP && ip6tables -I INPUT -i $D -j A22XIN; }
while :; do
  # /run/a22x-data-off: the user switched mobile data off in the panel (a22x-modemd)
  if [ -s $A ] && [ ! -e /run/a22x-data-off ] && ! ip -6 addr show dev $D 2>/dev/null | grep -q global; then
    fw || { log "firewall failed, interface not used"; sleep 5; continue; }
    set -- $(cat $A)
    nmcli device set $D managed no 2>/dev/null
    echo 0 > /proc/sys/net/ipv6/conf/$D/accept_ra
    ip link set dev $D addrgenmode none; ip link set dev $D up
    ip -6 addr add $1/64 dev $D nodad; ip -6 addr add $2/64 dev $D nodad
    ip -6 route replace default dev $D metric 900
    # The access point is IPv6 only: a DNS64 resolver makes IPv4-only sites reachable through the operator's NAT64.
    resolvectl dns $D 2001:4860:4860::6464 2001:4860:4860::64; resolvectl domain $D '~.'; resolvectl default-route $D yes
    log "internet configured"
  fi
  n=$((n+1)); sleep 1
done
