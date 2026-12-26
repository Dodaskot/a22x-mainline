//! Real sockets, in a network namespace of the test process only:
//! unshare -Urn TEST_BINARY --ignored linux
use super::*;
use std::net::TcpStream;

/// UE and proxy, for each IP version.
const ENDS: [(&str, &str); 2] = [
    ("2001:db8:1::1", "2001:db8:2::1"),
    ("::ffff:192.0.2.1", "::ffff:198.51.100.1"),
];

fn ip(s: &str) -> Ipv6Addr {
    s.parse().unwrap()
}

fn wait<T>(mut step: impl FnMut() -> Option<T>) -> T {
    let limit = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = step() {
            return value;
        }
        assert!(Instant::now() < limit, "no local progress");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
#[ignore = "needs a private network namespace with CAP_NET_ADMIN and CAP_NET_RAW"]
fn interface_bound_sockets_and_the_private_tcp_endpoint() {
    let interfaces = std::fs::read_to_string("/proc/self/net/dev").unwrap();
    assert_eq!(interfaces.lines().count(), 3, "not an empty namespace");
    enable(1).unwrap();
    for (a, b) in ENDS {
        own(1, ip(a)).unwrap();
        own(1, ip(b)).unwrap();
        both_ends(a, b);
    }
}

fn both_ends(a: &'static str, b: &'static str) {
    let (mut ours, mut theirs) = (Linux::on("lo"), Linux::on("lo"));
    assert!(Linux::new(Slot::Two).offer(ip(a), ip(b)).is_err());

    let mut buffer = [0; 4096];
    let mut sockets = [
        (
            ours.offer(ip(a), ip(b)).unwrap(),
            theirs.offer(ip(b), ip(a)).unwrap(),
        ),
        (
            ours.esp(ip(a), ip(b)).unwrap(),
            theirs.esp(ip(b), ip(a)).unwrap(),
        ),
    ];
    for (near, far) in &mut sockets {
        assert!(near.recv(&mut buffer).unwrap().is_none());
        // Longer than one link MTU, like a real protected REGISTER.
        for n in [40, 3000] {
            near.send(&vec![7; n]).unwrap();
            let got = wait(|| far.recv(&mut buffer).unwrap());
            assert!(got == n && buffer[..n].iter().all(|&b| b == 7));
        }
        far.send(b"answer").unwrap();
        assert_eq!(wait(|| near.recv(&mut buffer).unwrap()), 6);
    }

    let mut helper = ours.stream(ip(a), ip(b), 5062).unwrap();
    let mut near = wait(|| helper.poll()).unwrap();
    assert!(near.accept().unwrap().is_none());
    let (tun, far) = sync_channel(1);
    let (tcp, stream) = sync_channel(1);
    std::thread::spawn(move || {
        tun.send(isolated(ip(b), ip(a)).unwrap()).unwrap();
        tcp.send(TcpStream::connect(target(ip(a), 5062)).unwrap())
            .unwrap();
    });
    let mut far = far.recv().unwrap();
    let mut accepted = None;
    let mut connected = None;
    let mut relay = |near: &mut Box<dyn Tunnel>| {
        while let Some(n) = near.recv(&mut buffer).unwrap() {
            // The bare TUN of the far end has the packets of the kernel.
            let v4 = frame_to_v4(&buffer[..n]);
            let _ = far.write(v4.as_deref().unwrap_or(&buffer[..n]));
        }
        while let Ok(n) = far.read(&mut buffer) {
            let n = match buffer[0] >> 4 {
                4 => v4_to_frame(&mut buffer, n).unwrap(),
                _ => n,
            };
            near.send(&buffer[..n]).unwrap();
        }
    };
    wait(|| {
        relay(&mut near);
        accepted = accepted.take().or_else(|| near.accept().unwrap());
        connected = connected.take().or_else(|| stream.try_recv().ok());
        (accepted.is_some() && connected.is_some()).then_some(())
    });
    let ((mut server, from), mut client) = (accepted.unwrap(), connected.unwrap());
    assert_eq!(*from.ip(), ip(b));
    client.write_all(b"NOTIFY").unwrap();
    let mut text = [0; 6];
    wait(|| {
        relay(&mut near);
        server.read(&mut text).ok()
    });
    assert_eq!(&text, b"NOTIFY");
    // Both endpoints are private. Relay only packets emitted by their
    // TUNs and verify segmentation of a request larger than the link MTU.
    let mut serving = ours.stream(ip(b), ip(a), 5072).unwrap();
    let mut far_end = wait(|| serving.poll()).unwrap();
    let mut opening = ours.connect(ip(a), ip(b), (5071, 5072)).unwrap();
    let mut near_end = wait(|| opening.poll()).unwrap();
    assert!(near_end.accept().is_err());
    assert!(far_end.client().is_err());
    let mut remote = None;
    let request = [b'a'; 2250];
    let mut seen = Vec::new();
    let mut written = 0;
    let mut sizes = Vec::new();
    let mut read = [0; 257];
    wait(|| {
        while let Some(n) = near_end.recv(&mut buffer).unwrap() {
            assert!(n <= MTU as usize);
            sizes.push(n);
            far_end.send(&buffer[..n]).unwrap();
        }
        while let Some(n) = far_end.recv(&mut buffer).unwrap() {
            near_end.send(&buffer[..n]).unwrap();
        }
        if remote.is_none() {
            if let Some((stream, from)) = far_end.accept().unwrap() {
                assert_eq!((*from.ip(), from.port()), (ip(a), 5071));
                remote = Some(stream);
            }
        }
        if written < request.len() {
            if let Some(stream) = near_end.client().unwrap() {
                written += stream.write(&request[written..]).unwrap();
            }
        }
        if let Some(server) = &mut remote {
            if let Ok(n) = server.read(&mut read) {
                seen.extend_from_slice(&read[..n]);
            }
        }
        (seen.len() >= request.len()).then_some(())
    });
    assert_eq!(seen, request);
    assert!(sizes.iter().filter(|n| **n > 100).count() >= 2);
    sip_client_and_server(&mut ours, (a, b));
    drop(sockets);
    plain_sockets(&mut ours, &mut theirs, (a, b));
    // The namespace of the test itself still has only lo.
    let interfaces = std::fs::read_to_string("/proc/self/net/dev").unwrap();
    assert_eq!(interfaces.lines().count(), 3);
    for (local, peer, port) in [
        (a, a, 1),
        (a, b, 0),
        ("::1", b, 1),
        (a, "fe80::1", 1),
        (ENDS[0].0, ENDS[1].1, 1),
    ] {
        assert!(private(ip(local), ip(peer), port).is_err());
        assert!(endpoint(ip(local), ip(peer), port, Some(5060)).is_err());
    }
    assert!(endpoint(ip(a), ip(b), 5060, Some(0)).is_err());
}

/// The cell and an ePDG can name the same proxy, and give the same address.
/// The kernel knows the session of the cell only.
#[cfg(all(feature = "swu", feature = "lab"))]
#[test]
#[ignore = "needs a private network namespace with CAP_NET_ADMIN and CAP_NET_RAW"]
fn a_tunnel_and_the_cell_do_not_mix_a_proxy_which_both_have() {
    use crate::{
        lab::Numbers,
        swu::{
            lab::{settings, Card, Gateway, Quirk, LOCAL, PCSCF},
            Path,
        },
    };
    let (address, proxy) = (ip(LOCAL), ip(PCSCF));
    enable(1).unwrap();
    own(1, address).unwrap();
    own(1, proxy).unwrap();
    let (mut gateway, mut card) = (Gateway::new(Quirk::None), Card::new());
    let mut path = Path::new(settings(), gateway.link(), Box::new(Numbers(7)), 1);
    let mut at = 1;
    let mut step = |path: &mut Path, gateway: &mut Gateway| {
        for _ in 0..40 {
            path.poll(at, &mut card);
            gateway.poll();
            at += 10_000_000;
        }
    };
    step(&mut path, &mut gateway);
    let given = path.assignment().unwrap();
    assert_eq!((given.local, &given.pcscf[..]), (address, &[proxy][..]));
    gateway.inner.clear();

    let mut buffer = [0; 4096];
    let (mut cell, mut far) = (Linux::on("lo"), Linux::on("lo"));
    let mut tunnel = path.net(Box::new(Linux::on("lo"))).unwrap();
    for esp in [false, true] {
        let open = |net: &mut dyn Net, from, to| match esp {
            true => net.esp(from, to).unwrap(),
            false => net.offer(from, to).unwrap(),
        };
        let mut by_cell = open(&mut cell, address, proxy);
        let mut proxy_of_cell = open(&mut far, proxy, address);
        let mut by_wifi = open(&mut *tunnel, address, proxy);
        by_wifi.send(b"by wifi").unwrap();
        by_cell.send(b"by the cell").unwrap();
        let n = wait(|| proxy_of_cell.recv(&mut buffer).unwrap());
        assert_eq!(&buffer[..n], b"by the cell");
        step(&mut path, &mut gateway);
        assert!(proxy_of_cell.recv(&mut buffer).unwrap().is_none());
        assert_eq!(std::mem::take(&mut gateway.inner).len(), 1);
        proxy_of_cell.send(b"answer").unwrap();
        assert_eq!(wait(|| by_cell.recv(&mut buffer).unwrap()), 6);
        step(&mut path, &mut gateway);
        assert!(by_wifi.recv(&mut buffer).unwrap().is_none());
    }
    // The same port of the same address for TCP, too.
    let mut one = cell.stream(address, proxy, 5062).unwrap();
    let mut two = tunnel.stream(address, proxy, 5062).unwrap();
    wait(|| one.poll()).unwrap();
    wait(|| two.poll()).unwrap();
}

/// SIP without associations: any port of the proxy and nobody else.
fn plain_sockets(ours: &mut Linux, theirs: &mut Linux, (a, b): (&str, &str)) {
    let mut buffer = [0; 4096];
    let mut ue = ours.plain(ip(a), ip(b), 5062).unwrap();
    let mut proxy = theirs.plain(ip(b), ip(a), SIP).unwrap();
    let far = |from: &str| UdpSocket::bind(target(ip(from), 40_000)).unwrap();
    ue.send(b"REGISTER").unwrap();
    assert_eq!(wait(|| proxy.recv(&mut buffer).unwrap()), 8);
    far(a).send_to(b"stranger", target(ip(a), 5062)).unwrap();
    far(b).send_to(b"answer", target(ip(a), 5062)).unwrap();
    let n = wait(|| ue.recv(&mut buffer).unwrap());
    assert_eq!(&buffer[..n], b"answer");

    let listen = |net: &mut Linux, port| {
        let mut opening = net.plain_stream(ip(a), ip(b), port).unwrap();
        opening.poll().unwrap().unwrap()
    };
    let mut listener = listen(ours, 5062);
    assert!(ours.plain_stream(ip(a), ip(b), 5062).is_err());
    let mut client = TcpStream::connect(target(ip(a), 5062)).unwrap();
    let (mut server, _) = wait(|| listener.accept().unwrap());
    client.write_all(b"INVITE").unwrap();
    let mut text = [0; 6];
    wait(|| server.read(&mut text).ok());
    assert_eq!(&text, b"INVITE");
    // The port is free for the next listener while that call goes on.
    drop(listener);
    drop(listen(ours, 5062));

    let mut proxy = listen(theirs, SIP);
    let mut opening = ours.plain_connect(ip(b), ip(a)).unwrap();
    let mut dial = opening.poll().unwrap().unwrap();
    let (mut server, from) = wait(|| proxy.accept().unwrap());
    assert_eq!(*from.ip(), ip(b));
    wait(|| {
        dial.client()
            .unwrap()
            .map(|s| s.write_all(b"UPDATE").unwrap())
    });
    wait(|| server.read(&mut text).ok());
    assert_eq!(&text, b"UPDATE");
    assert!(dial.recv(&mut buffer).unwrap().is_none());
}

#[test]
fn a_frame_and_an_ipv4_packet_are_the_same_segment() {
    let (a, b) = (ip(ENDS[1].0), ip(ENDS[1].1));
    let mut frame = vec![0u8; FRAME];
    (frame[0], frame[5], frame[6], frame[7]) = (0x60, 21, crate::esp::TCP, 64);
    frame[8..24].copy_from_slice(&a.octets());
    frame[24..40].copy_from_slice(&b.octets());
    frame.extend(0..21);
    let packet = frame_to_v4(&frame).unwrap();
    assert_eq!(packet[..10], [0x45, 0, 0, 41, 0, 0, 0x40, 0, 64, 6]);
    assert_eq!(crate::esp::checksum(&[&packet[..20]]), 0);
    let mut buffer = packet.clone();
    buffer.resize(100, 0);
    let n = v4_to_frame(&mut buffer, packet.len()).unwrap();
    assert_eq!(buffer[..n], frame);
    // Fragments, wrong lengths and no room.
    for (at, value) in [(6, 0x20), (3, 40), (0, 0x44)] {
        let mut bad = packet.clone();
        bad[at] = value;
        bad.resize(100, 0);
        assert!(v4_to_frame(&mut bad, packet.len()).is_none());
    }
    assert!(v4_to_frame(&mut packet.clone(), packet.len()).is_none());
    // Nothing changes for IPv6.
    frame[8..24].copy_from_slice(&ip(ENDS[0].0).octets());
    assert!(frame_to_v4(&frame).is_none());
}

/// Exercise the same polling path as the registered UE. Each endpoint has
/// its own isolated kernel stack. No route to a physical interface exists.
fn sip_client_and_server(net: &mut Linux, (a, b): (&str, &str)) {
    use crate::outbound::{Outbound, Route, StreamProgress};
    let (a, b) = (ip(a), ip(b));
    let mut serving = net.stream(b, a, 5082).unwrap();
    let mut server = wait(|| serving.poll()).unwrap();
    let mut client = None;
    let headers = "Via: SIP/2.0/TCP host;branch=z9hG4bK-1\r\nFrom: a\r\nTo: b\r\nCall-ID: synthetic\r\nCSeq: 1 INVITE\r\n";
    let request = format!(
        "INVITE sip:b@example.invalid SIP/2.0\r\n{headers}Content-Length: 1750\r\n\r\n{}",
        "x".repeat(1750)
    );
    let response = format!("SIP/2.0 200 OK\r\n{headers}Content-Length: 0\r\n\r\n");
    let start = Instant::now();
    assert_eq!(
        Outbound::enqueue(&mut client, 0, None, request.as_bytes(), || net.connect(
            a,
            b,
            (5081, 5082)
        )),
        StreamProgress::Opening
    );
    let mut peer = None;
    let mut wire = [0; 4096];
    let mut chunk = [0; 193];
    let mut bytes = vec![];
    let mut progress = Vec::new();
    let mut replies = Vec::new();
    let mut replied = false;
    wait(|| {
        Outbound::poll(
            start.elapsed().as_nanos() as u64,
            &mut client,
            Route {
                local: a,
                peer: b,
                ports: (5081, 5082),
            },
            &mut wire,
            |segment| {
                let mut packet = vec![0u8; 40 + segment.len()];
                assert!(packet.len() <= MTU as usize);
                packet[0] = 0x60;
                packet[4..6].copy_from_slice(&(segment.len() as u16).to_be_bytes());
                packet[6] = crate::esp::TCP;
                packet[7] = 64;
                packet[8..24].copy_from_slice(&a.octets());
                packet[24..40].copy_from_slice(&b.octets());
                packet[40..].copy_from_slice(segment);
                server.send(&packet).unwrap();
            },
            &mut replies,
            &mut progress,
        );
        while let Some(n) = server.recv(&mut wire).unwrap() {
            if n >= 60 && wire[6] == crate::esp::TCP {
                assert!(crate::agent::segment_matches(&wire[40..n], (5082, 5081)));
                client.as_mut().unwrap().receive(a, b, &wire[40..n]);
            }
        }
        if peer.is_none() {
            if let Some((stream, addr)) = server.accept().unwrap() {
                assert_eq!((*addr.ip(), addr.port()), (a, 5081));
                peer = Some(stream);
            }
        }
        if let Some(socket) = &mut peer {
            if let Ok(n) = socket.read(&mut chunk) {
                bytes.extend_from_slice(&chunk[..n]);
            }
            if !replied && bytes.len() >= request.len() {
                assert_eq!(bytes, request.as_bytes());
                socket.write_all(response.as_bytes()).unwrap();
                replied = true;
            }
        }
        (!replies.is_empty()).then_some(())
    });
    assert_eq!(replies, [response]);
    assert_eq!(
        progress,
        [StreamProgress::Connected, StreamProgress::Written]
    );
    assert!(client.as_ref().unwrap().wake(100).is_none());
}

/// One interface as the driver has it, whose packets the test reads.
fn sim(name: &str, local: Ipv6Addr) -> (File, u32) {
    let tun = File::options()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/net/tun")
        .unwrap();
    // SAFETY: as in isolated().
    let index = unsafe {
        let mut request: libc::ifreq = zeroed();
        for (to, from) in request.ifr_name.iter_mut().zip(name.bytes()) {
            *to = from as libc::c_char;
        }
        request.ifr_ifru.ifru_flags = (libc::IFF_TUN | libc::IFF_NO_PI) as libc::c_short;
        check(libc::ioctl(tun.as_raw_fd(), libc::TUNSETIFF, &mut request)).unwrap();
        libc::if_nametoindex(request.ifr_name.as_ptr())
    };
    enable(index).unwrap();
    own(index, local).unwrap();
    (tun, index)
}

/// The host route of a22x-ims-net to a proxy.
fn proxy_route(kind: u16, flags: libc::c_int, index: u32, local: Ipv6Addr, peer: Ipv6Addr) {
    let (to, bits) = binary(peer);
    let mut row = vec![0; 12];
    row[0] = family(peer) as u8;
    row[1] = bits;
    row[4] = libc::RT_TABLE_MAIN;
    row[5] = 240;
    row[6] = if bits == 32 { libc::RT_SCOPE_LINK } else { 0 };
    row[7] = libc::RTN_UNICAST;
    attribute(&mut row, libc::RTA_DST, &to);
    attribute(&mut row, libc::RTA_OIF, &index.to_ne_bytes());
    attribute(&mut row, libc::RTA_PREFSRC, &binary(local).0);
    let metric = a22x_ims_core::address::route_metric(index);
    attribute(&mut row, libc::RTA_PRIORITY, &metric.to_ne_bytes());
    change(kind, flags, &row).unwrap();
}

/// Source, destination and protocol of a packet, and where they are.
fn ends(packet: &[u8]) -> (std::ops::Range<usize>, std::ops::Range<usize>, u8, usize) {
    match packet[0] >> 4 {
        4 => (12..16, 16..20, packet[9], 20),
        _ => (8..24, 24..40, packet[6], 40),
    }
}

/// The next packet of this protocol which has left through the interface.
fn sent(tun: &mut File, protocol: u8) -> Option<Vec<u8>> {
    let mut buffer = [0; 2048];
    while let Ok(n) = tun.read(&mut buffer) {
        if ends(&buffer[..n]).2 == protocol {
            return Some(buffer[..n].to_vec());
        }
    }
    None
}

/// Two cards of one network, 23.12.: both got the same proxy. Each line keeps
/// its interface, its answers and its associations, in whatever order they
/// come, and when the other card is taken out.
#[test]
#[ignore = "needs a private network namespace with CAP_NET_ADMIN and CAP_NET_RAW"]
fn two_sims_share_a_proxy_and_nothing_else() {
    const UDP: u8 = 17;
    let cases = [
        (["2001:db8:3::1", "2001:db8:3::2"], "2001:db8:4::1"),
        (
            ["::ffff:203.0.113.1", "::ffff:203.0.113.2"],
            "::ffff:203.0.113.9",
        ),
    ];
    for (locals, peer) in cases {
        for order in [[0, 1], [1, 0]] {
            let locals = locals.map(ip);
            let peer = ip(peer);
            let names = ["simone", "simtwo"];
            let mut tuns: Vec<_> = (0..2).map(|i| sim(names[i], locals[i])).collect();
            for i in order {
                proxy_route(libc::RTM_NEWROUTE, CREATE, tuns[i].1, locals[i], peer);
            }
            let mut nets = names.map(Linux::on);
            // UDP for the first REGISTER, ESP for everything after it.
            for protocol in [UDP, ESP as u8] {
                let mut sockets: Vec<_> = (0..2)
                    .map(|i| {
                        if protocol == UDP {
                            nets[i].offer(locals[i], peer).unwrap()
                        } else {
                            nets[i].esp(locals[i], peer).unwrap()
                        }
                    })
                    .collect();
                let mut buffer = [0; 2048];
                for i in 0..2 {
                    // The same bytes, so also the same SPI, on both lines.
                    sockets[i].send(b"\0\0\x12\x34REGISTER").unwrap();
                    let packet = wait(|| sent(&mut tuns[i].0, protocol));
                    assert!(sent(&mut tuns[1 - i].0, protocol).is_none());
                    let (from, to, _, body) = ends(&packet);
                    assert_eq!(packet[from.clone()], binary(locals[i]).0[..]);
                    assert_eq!(packet[to.clone()], binary(peer).0[..]);
                    // The answer. Swapped ends leave every checksum as it is.
                    let mut answer = packet.clone();
                    answer[from.clone()].copy_from_slice(&packet[to.clone()]);
                    answer[to].copy_from_slice(&packet[from]);
                    if protocol == UDP {
                        let ports = [&packet[body + 2..body + 4], &packet[body..body + 2]].concat();
                        answer[body..body + 4].copy_from_slice(&ports);
                    }
                    // On the wrong interface nobody takes it.
                    tuns[1 - i].0.write_all(&answer).unwrap();
                    std::thread::sleep(Duration::from_millis(20));
                    for socket in &mut sockets {
                        assert!(socket.recv(&mut buffer).unwrap().is_none());
                    }
                    tuns[i].0.write_all(&answer).unwrap();
                    assert_eq!(wait(|| sockets[i].recv(&mut buffer).unwrap()), 12);
                    assert!(sockets[1 - i].recv(&mut buffer).unwrap().is_none());
                }
            }
            // One card is taken out. The other line goes on.
            let (gone, stays) = (order[0], order[1]);
            proxy_route(libc::RTM_DELROUTE, 0, tuns[gone].1, locals[gone], peer);
            let mut socket = nets[stays].offer(locals[stays], peer).unwrap();
            socket.send(b"again").unwrap();
            wait(|| sent(&mut tuns[stays].0, UDP));
            assert!(sent(&mut tuns[gone].0, UDP).is_none());
        }
    }
}
