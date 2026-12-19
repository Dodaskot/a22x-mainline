#!/bin/sh
# Closes the phone to connections from the mobile network, IPv6 and (n059+, sessions with IPv4) IPv4 alike: answers to
# its own connections and ICMP come in, nothing else. IPv6 is never forwarded. IPv4 may be forwarded out (the Wi-Fi
# hotspot: NetworkManager's shared mode masquerades it and turns forwarding on only while it runs); from the mobile
# network only answers are forwarded back. Fails when that is not possible: then mobile data stays off.
D=a22x0
ip6tables -C INPUT -i $D -j A22XIN 2>/dev/null && iptables -C INPUT -i $D -j A22XIN4 2>/dev/null &&
  iptables -C FORWARD -i $D -j A22XFWD4 2>/dev/null && exit 0
ip6tables -N A22XIN 2>/dev/null; ip6tables -F A22XIN
ip6tables -A A22XIN -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT && ip6tables -A A22XIN -p icmpv6 -j ACCEPT &&
ip6tables -A A22XIN -j DROP &&
{ ip6tables -C FORWARD -i $D -j DROP 2>/dev/null || ip6tables -I FORWARD -i $D -j DROP; } &&
{ ip6tables -C FORWARD -o $D -j DROP 2>/dev/null || ip6tables -I FORWARD -o $D -j DROP; } &&
{ ip6tables -C INPUT -i $D -j A22XIN 2>/dev/null || ip6tables -I INPUT -i $D -j A22XIN; } || exit 1
iptables -N A22XIN4 2>/dev/null; iptables -F A22XIN4
iptables -N A22XFWD4 2>/dev/null; iptables -F A22XFWD4
iptables -A A22XIN4 -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT && iptables -A A22XIN4 -p icmp -j ACCEPT &&
iptables -A A22XIN4 -j DROP &&
iptables -A A22XFWD4 -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT && iptables -A A22XFWD4 -j DROP &&
{ iptables -C FORWARD -i $D -j A22XFWD4 2>/dev/null || iptables -I FORWARD -i $D -j A22XFWD4; } &&
{ iptables -C INPUT -i $D -j A22XIN4 2>/dev/null || iptables -I INPUT -i $D -j A22XIN4; } || exit 1
# the older rules: no IPv4 at all from the mobile network, no IPv4 forwarding to or from it
while iptables -C INPUT -i $D -j DROP 2>/dev/null; do iptables -D INPUT -i $D -j DROP; done
while iptables -C FORWARD -i $D -j DROP 2>/dev/null; do iptables -D FORWARD -i $D -j DROP; done
while iptables -C FORWARD -o $D -j DROP 2>/dev/null; do iptables -D FORWARD -o $D -j DROP; done
exit 0
