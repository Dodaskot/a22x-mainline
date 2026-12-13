#!/bin/sh
# Bring the IMS interface a22x1 up: address from the network's router advertisement (the module opens the session).
# Only the operator's two IMS servers are reached through it; ordinary traffic never takes this interface.
[ -e /sys/class/net/a22x1 ] || exit 1
sysctl -qw net.ipv6.conf.a22x1.accept_ra=2 net.ipv6.conf.a22x1.autoconf=1 net.ipv6.conf.a22x1.accept_ra_defrtr=0
ip link set a22x1 up
ip -6 route del default dev a22x1 2>/dev/null
ok=1
for i in 1 2 3 4 5 6; do
	ip -6 addr show dev a22x1 scope global | grep -q inet6 && { ok=0; break; }
	python3 -c "
import socket,struct;s=socket.socket(socket.AF_INET6,socket.SOCK_RAW,socket.IPPROTO_ICMPV6);s.setsockopt(socket.SOL_SOCKET,socket.SO_BINDTODEVICE,b'a22x1');s.setsockopt(socket.IPPROTO_IPV6,socket.IPV6_MULTICAST_HOPS,255);s.sendto(struct.pack('!BBHI',133,0,0,0),('ff02::2',0,0,socket.if_nametoindex('a22x1')))"
	sleep 2
done
[ $ok = 0 ] || exit 1
# The driver writes one link-local address and exactly two proxy slots.
set -f
fields=$(cat /sys/class/net/a22x1/ifalias 2>/dev/null) || exit 1
set -- $fields
[ "$#" -eq 3 ] || exit 1
result=1
last=
for p in "$2" "$3"; do
    case "$p" in
        ''|::|::1|[fF][fF]??:*|::[fF][fF][fF][fF]:*|*[!0-9a-fA-F:]*) continue ;;
        *:*) ;;
        *) continue ;;
    esac
    [ "$p" != "$last" ] || continue
    last=$p
    if ip -6 route replace "$p" dev a22x1 2>/dev/null; then
        result=0
    else
        echo "IMS route update failed" >&2
    fi
done
exit "$result"
