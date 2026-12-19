//! Real sockets, in a network namespace of the test process only:
//! unshare -Urn TEST_BINARY --ignored linux
use super::*;
use std::net::TcpStream;

const A: &str = "2001:db8:1::1";
const B: &str = "2001:db8:2::1";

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
    own(1, ip(A)).unwrap();
    own(1, ip(B)).unwrap();
    let (mut ours, mut theirs) = (Linux::on("lo"), Linux::on("lo"));
    assert!(Linux::new(Slot::Two).offer(ip(A), ip(B)).is_err());

    let mut buffer = [0; 4096];
    let mut sockets = [
        (
            ours.offer(ip(A), ip(B)).unwrap(),
            theirs.offer(ip(B), ip(A)).unwrap(),
        ),
        (
            ours.esp(ip(A), ip(B)).unwrap(),
            theirs.esp(ip(B), ip(A)).unwrap(),
        ),
    ];
    for (a, b) in &mut sockets {
        assert!(a.recv(&mut buffer).unwrap().is_none());
        // Longer than one link MTU, like a real protected REGISTER.
        for n in [40, 3000] {
            a.send(&vec![7; n]).unwrap();
            let got = wait(|| b.recv(&mut buffer).unwrap());
            assert!(got == n && buffer[..n].iter().all(|&b| b == 7));
        }
        b.send(b"answer").unwrap();
        assert_eq!(wait(|| a.recv(&mut buffer).unwrap()), 6);
    }

    let mut helper = ours.stream(ip(A), ip(B), 5062).unwrap();
    let mut near = wait(|| helper.poll()).unwrap();
    assert!(near.accept().unwrap().is_none());
    let (tun, far) = sync_channel(1);
    let (tcp, stream) = sync_channel(1);
    std::thread::spawn(move || {
        tun.send(isolated(ip(B), ip(A)).unwrap()).unwrap();
        tcp.send(TcpStream::connect((ip(A), 5062)).unwrap())
            .unwrap();
    });
    let mut far = far.recv().unwrap();
    let mut accepted = None;
    let mut connected = None;
    let mut relay = |near: &mut Box<dyn Tunnel>| {
        while let Some(n) = near.recv(&mut buffer).unwrap() {
            let _ = far.write(&buffer[..n]);
        }
        while let Ok(n) = far.read(&mut buffer) {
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
    assert_eq!(*from.ip(), ip(B));
    client.write_all(b"NOTIFY").unwrap();
    let mut text = [0; 6];
    wait(|| {
        relay(&mut near);
        server.read(&mut text).ok()
    });
    assert_eq!(&text, b"NOTIFY");
    // The namespace of the test itself still has only lo.
    let interfaces = std::fs::read_to_string("/proc/self/net/dev").unwrap();
    assert_eq!(interfaces.lines().count(), 3);
    for (local, peer, port) in [(A, A, 1), (A, B, 0), ("::1", B, 1), (A, "fe80::1", 1)] {
        assert!(private(ip(local), ip(peer), port).is_err());
    }
}
