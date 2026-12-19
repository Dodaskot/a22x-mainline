use super::*;

fn bytes(s: &str) -> Option<Vec<u8>> {
    (s != "-").then(|| {
        s.as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    })
}

#[test]
fn current_python_reader_and_notification_arguments_match() {
    let process = PROCESS.lock().unwrap();
    let output = Command::new("python3")
        .args(["-I", "-B", "tests/offline/reference.py"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(process);
    let mut fixture = None;
    let mut cases = 0;
    let mut notices = 0;
    for line in String::from_utf8(output.stdout).unwrap().lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let [index, head, rows, sec, dedicated, cursor, fault, calls] = fields[..] else {
            panic!("bad oracle line");
        };
        let index = index.parse::<u64>().unwrap();
        if index == 0 {
            drop(fixture.take());
            let dir = Temp::new();
            fixture = Some((dir.bound(OWNER), dir));
        }
        let (w, dir) = fixture.as_mut().unwrap();
        dir.source("cb_heads", bytes(head).as_deref());
        dir.source("cb0", bytes(rows).as_deref());
        let now = NOW + index * AUTHORIZE_NS;
        let out = w.step(OWNER, now, bytes(sec).as_deref()).unwrap();
        cases += 1;
        assert_eq!(w.service.dedicated(), dedicated == "1", "source at {cases}");
        assert_eq!(w.service.cursor(), cursor.parse().ok(), "cursor at {cases}");
        assert_eq!(out.read_fault, fault == "1", "fault at {cases}");
        let expected = calls
            .split(',')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(out.ready.len(), expected.len(), "notify count at {cases}");
        for (ticket, call) in out.ready.iter().zip(expected) {
            let item = w
                .pending
                .iter()
                .find(|p| Key::from(&p.alert) == *ticket)
                .unwrap();
            let args = call
                .split(':')
                .map(|s| String::from_utf8(bytes(s).unwrap()).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                Helper::arguments(&item.alert),
                args.as_slice(),
                "argv at {cases}"
            );
            notices += 1;
        }
        assert!(dir.markers().is_empty());
    }
    assert_eq!(cases, 95);
    assert_eq!(notices, 33);
    eprintln!("synthetic Python differential: {cases} snapshots, {notices} notifications");
}
