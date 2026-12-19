use super::*;
use sha::digest;

const INVENTORY: [&str; 7] = [
    "bin/a22x-sim",
    "lib/a22x-modem/a22x-callaudio",
    "lib/a22x-modem/a22x-notify",
    "lib/a22x-modem/a22x-sim2-kick",
    "lib/a22x-modem/a22x-voice",
    "libexec/a22x-hfp/a22x-hfp-bridge",
    "libexec/a22x-hfp/hfp-select",
];
const REQUIRES: &str = r#"{"arch":"aarch64","board":"samsung,a22x","commands":["amixer","aplay","arecord","ip","pw-dump","pw-record","sha256sum","systemd-inhibit","xtables-nft-multi"],"dbus":"libdbus-1.so.3","glibc_min":"2.39","libraries":["ld-linux-aarch64.so.1","libasound.so.2","libc.so.6","libdbus-1.so.3","libgcc_s.so.1","libm.so.6","libpipewire-0.3.so.0","libsamplerate.so.0"],"mode":"native-r","optional_services":["NetworkManager.service","bluetooth.service"],"services":["dbus.service"],"state":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","user_services":["pipewire.service","wireplumber.service"]}"#;
const RUN: u64 = 41333789012;

pub fn put(path: &Path, data: &[u8], mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut fd = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(mode)
        .open(path)
        .unwrap();
    fd.write_all(data).unwrap();
    fd.set_permissions(fs::Permissions::from_mode(mode))
        .unwrap();
}

pub fn private(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
}

pub fn invoke(path: &Path, arch: u8) -> Command {
    match arch {
        62 => Command::new(path),
        183 => {
            let mut cmd = Command::new("/usr/bin/qemu-aarch64");
            cmd.args(["-L", "/sysroot"]).arg(path);
            cmd
        }
        _ => panic!("unsupported private CPU"),
    }
}

fn program(root: &Path, paired: bool) -> PathBuf {
    let image = fs::read("/fixture/a22x-modemd").unwrap();
    let selected = root.join(SELECTED);
    let helper = fs::read("/usr/bin/false").unwrap();
    let record = |data: &[u8]| format!(r#"{{"sha256":"{}","size":{}}}"#, digest(data), data.len());
    let mut base = Vec::new();
    for key in INVENTORY {
        put(&selected.join(key), &helper, 0o755);
        base.push(format!(r#""{key}":{}"#, record(&helper)));
    }
    let base = format!(
        concat!(
            r#"{{"files":{{{}}},"requires":{},"schema":"a22x-userspace-r1","version":"0.3.0+r.1"}}"#,
            "\n"
        ),
        base.join(","),
        REQUIRES.trim_end()
    );
    let description = format!(
        concat!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
            r#""component":"a22x-modemd-native","entry":"a22x-modemd","files":{{"a22x-modemd":{}}},"#,
            r#""requires":{{"explicit_selection":true,"only_provider":"org.freedesktop.ModemManager1","run_ns":"u64-decimal","#,
            r#""selection":"a22x-selection-r1","userspace":"a22x-userspace-r1"}},"#,
            r#""schema":"a22x-mm-component-r1","source_commit":"1111111111111111111111111111111111111111","version":"{}"}}"#,
            "\n"
        ),
        digest(include_bytes!("../../Cargo.lock")),
        record(&image),
        env!("CARGO_PKG_VERSION")
    );
    // The test namespace supplies inert local ELF files. Never launch either
    // helper, the selected owner or a service in a standin test.
    let binary = fs::read("/fixture/owner").unwrap();
    let launch = fs::read("/usr/bin/true").unwrap();
    let ready = fs::read("/usr/bin/echo").unwrap();
    let desc = if Path::new("/fixture/component.json").exists() {
        fs::read("/fixture/component.json").unwrap()
    } else {
        format!(
            concat!(
                r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","#,
                r#""component":"a22x-ofono-native","entry":"a22x-ofono-owner","files":{{"a22x-ofono-owner":{}}},"#,
                r#""requires":{{"authority":"org.a22x.ModemAuthority1","authority_version":1,"explicit_selection":true,"manager":"org.freedesktop.ModemManager1","only_provider":"org.ofono"}},"#,
                r#""schema":"a22x-ofono-component-v1","selectable_by_userspace_v1":false,"source_commit":"2222222222222222222222222222222222222222","version":"0.1.7"}}"#,
                "\n"
            ), digest(b"synthetic owner lock"), record(&binary)
        ).into_bytes()
    };
    let pair = if paired {
        put(&root.join(&OWNER[1..]), &binary, 0o755);
        put(
            &selected.join("libexec/a22x-ofono/component.json"),
            &desc,
            0o644,
        );
        for marker in ["ofono.enabled", "ofono.native"] {
            put(&selected.join(marker), b"1\n", 0o644);
        }
        put(&root.join(&READY[1..]), &ready, 0o755);
        put(&root.join(&LAUNCH[1..]), &launch, 0o755);
        put(
            &root.join("run/systemd/system/a22x-ofono.service"),
            include_bytes!("../../profile/a22x-ofono-r1.service.in"),
            0o644,
        );
        format!(
            r#""mm_ofono_pair":true,"mode":"native-r","ofono":true,"ofono_component":"a22x-ofono-component-v1","ofono_native_sha256":"{}","#,
            digest(&desc),
        )
    } else {
        r#""mode":"native-r","ofono":false,"#.to_owned()
    };
    let hashes = format!(
        "{} {} {} {} {} {} {}",
        digest(base.as_bytes()),
        digest(description.as_bytes()),
        digest(&desc),
        digest(&image),
        digest(&binary),
        digest(&launch),
        digest(&ready)
    );
    put(
        &root.join(PINS),
        format!("R1 boot 0.3.0+r.1 {hashes}\nR1 package 0.3.0+r.1 {hashes}\n").as_bytes(),
        0o644,
    );
    let receipt = format!(
        concat!(
            r#"{{"entry":"/run/a22x-selected/libexec/a22x-mm/a22x-modemd","fallback":"refuse","manifest_sha256":"{}","#,
            r#""mm_component":"a22x-mm-component-r1","mm_data_native":true,"mm_inbox_native":true,"mm_native_sha256":"{}",{}"origin":"/run/a22x/native-r","#,
            r#""reason":"boot-selected","root":"/run/a22x-selected","schema":"a22x-selection-r1","source":"boot","#,
            r#""state":"selected","state_schema":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","#,
            r#""userspace_schema":"a22x-userspace-r1","version":"0.3.0+r.1"}}"#,
            "\n"
        ),
        digest(base.as_bytes()),
        digest(description.as_bytes()),
        pair
    );
    let entry = selected.join("libexec/a22x-mm/a22x-modemd");
    put(&entry, &image, 0o755);
    put(
        &entry.with_file_name("component.json"),
        description.as_bytes(),
        0o644,
    );
    put(&selected.join("runtime.json"), base.as_bytes(), 0o644);
    put(&selected.join("selection.json"), receipt.as_bytes(), 0o644);
    put(
        &root.join("run/a22x-selector.lock"),
        digest(receipt.as_bytes()).as_bytes(),
        0o600,
    );
    for marker in ["mm.native", "mm.inbox.native", "mm.data.native"] {
        put(&selected.join(marker), b"1\n", 0o644);
    }
    for path in ["run/a22x/share/dbus-1/system.d", "etc/dbus-1/system.d"] {
        put(
            &root.join(path).join("a22x-modemd.conf"),
            include_bytes!("../../profile/a22x-modemd.conf"),
            0o644,
        );
        if paired {
            put(
                &root.join(path).join("a22x-ofono.conf"),
                include_bytes!("../../../../portable/policy/a22x-ofono.conf"),
                0o644,
            );
        }
    }
    for name in [
        "usr/bin/systemd-inhibit",
        "usr/bin/ip",
        "usr/sbin/xtables-nft-multi",
    ] {
        put(&root.join(name), &helper, 0o755);
    }
    put(
        &root.join("run/systemd/system/a22x-modemd.service"),
        include_bytes!("../../profile/a22x-modemd-r1.service.in"),
        0o644,
    );
    put(
        &root.join("run/systemd/system/a22x-sms-store.service"),
        include_bytes!("../../profile/a22x-sms-store.service.in"),
        0o644,
    );
    put(
        &root.join("run/systemd/system/a22x-modemd.service.d/00-a22x-boot-layout.conf"),
        b"[Service]\nExecCondition=/run/a22x/libexec/a22x-layout %n\n",
        0o644,
    );
    entry
}

fn data_inputs(root: &Path) {
    symlink("../bin/ip", root.join("usr/sbin/ip")).unwrap();
    fs::create_dir_all(root.join("etc/alternatives")).unwrap();
    for name in ["iptables", "ip6tables"] {
        symlink(
            format!("/etc/alternatives/{name}"),
            root.join("usr/sbin").join(name),
        )
        .unwrap();
        symlink(
            format!("/usr/sbin/{name}-nft"),
            root.join("etc/alternatives").join(name),
        )
        .unwrap();
        symlink(
            "xtables-nft-multi",
            root.join(format!("usr/sbin/{name}-nft")),
        )
        .unwrap();
    }
    fs::create_dir_all(root.join("sys/class/net")).unwrap();
    symlink(
        "../../devices/virtual/net/a22x0",
        root.join("sys/class/net/a22x0"),
    )
    .unwrap();
    put(
        &root.join("sys/devices/virtual/net/a22x0/ifalias"),
        b"test 2001:db8::11 v4=192.0.2.3 dns4=192.0.2.7\n",
        0o644,
    );
    put(
        &root.join("sys/devices/virtual/net/a22x0/ifindex"),
        b"11\n",
        0o444,
    );
    put(
        &root.join("proc/sys/net/ipv6/conf/a22x0/addr_gen_mode"),
        b"1\n",
        0o644,
    );
    put(&root.join("etc/a22x/data-sim"), b"1\n", 0o644);
    put(
        &root.join("etc/passwd"),
        b"a22x-lab:x:23456:23456:test:/nonexistent:/bin/false\n",
        0o644,
    );
    put(&root.join("etc/group"), b"a22x-phone:x:23456:\n", 0o644);
    for lane in ["a22x-volte", "a22x-volte2"] {
        put(&root.join(SELECTED).join("lib").join(lane).join("media-stock.json"),
            b"{\"fixture\":{\"unused\":[null,0,true]},\"data_profiles_v1\":{\"00101\":[\"ipv4v6\",\"data.test\"]}}\n",0o600);
    }
    let mbpi = root.join("usr/share/mobile-broadband-provider-info");
    put(
        &mbpi.join("serviceproviders.xml"),
        b"<r><network-id mcc=\"001\" mnc=\"01\"/></r>\n",
        0o644,
    );
    put(
        &mbpi.join("apns-conf.xml"),
        b"<apns><apn mcc=\"001\" mnc=\"01\" apn=\"attach.test\" type=\"default,supl\"/></apns>\n",
        0o644,
    );
}

fn stamp() -> u32 {
    let mut clock = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock points to one writable timespec.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut clock) },
        0
    );
    (clock.tv_sec * 1000 + clock.tv_nsec / 1_000_000) as u32
}
fn update(path: &Path, body: String) {
    let tmp = path.with_extension("writing");
    put(&tmp, body.as_bytes(), 0o600);
    fs::rename(tmp, path).unwrap();
}
fn secondary(root: &Path, epoch: u32, boundary: u32, locked: bool) {
    let row = if locked {
        "cs_event=0 ps_event=0".to_owned()
    } else {
        format!("cs_event={} ps_event={}", boundary + 1, boundary + 2)
    };
    let data = if locked {
        "status=PIN_REQUIRED cs=-1 ps=-1 cs_act=-1 ps_act=-1"
    } else {
        "status=READY cs=6 ps=6 cs_act=33 ps_act=33"
    };
    let events = if locked { boundary } else { boundary + 2 };
    update(&root.join("n084/sim2_v2"),format!("version=2 run_ns={RUN} channel=195 boundary={boundary} card_event={boundary} {row} epoch={epoch} events={events} {data}\n"));
}
pub fn replace(root: &Path) {
    secondary(root, 8, 21, false)
}
pub fn locked(root: &Path) {
    secondary(root, 6, 12, true)
}
pub fn ack(root: &Path, submit: bool) {
    let path = root.join("n084/calls1");
    let (seq, body) = if submit {
        (33, "04010300000023")
    } else {
        (32, "040a02039121f30000000000000000")
    };
    update(
        &path,
        format!(
            "{}{seq} {} {body}\n",
            fs::read_to_string(&path).unwrap(),
            stamp()
        ),
    );
}

pub fn tree(root: &Path, paired: bool) -> (PathBuf, File) {
    let entry = program(root, paired);
    data_inputs(root);
    private(&root.join(JOURNAL));
    let n = root.join("n084");
    private(&n);
    put(&n.join("state"),format!("stop=0 finished=0 error=0 blocked=0 t_first=41333\nd17q_v=1 d17d_v=1 d17e_run={RUN} d17d_run={RUN}\nregistered=12 domain=3 state=2 act=33 scg=0 rsrp=-92 nr_rsrp=0\ncall=0xabc fs_total=18446744073709551615\npdn=5\n").as_bytes(),0o400);
    put(&n.join("sim-card-status"),b"SIM1 READY events=2 latest=INIT_COMPLETE query=READY\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n",0o600);
    put(
        &n.join("data_lane"),
        b"lane=0 phase=5 want=0 step=0 fail=0 switches=0\n",
        0o600,
    );
    put(&n.join("inbox2"), b"", 0o600);
    for name in ["home_head_v1", "dual_v1", "home_v1"] {
        put(&n.join(name), b"invalid\n", 0o400);
    }
    for name in ["calls", "calls1"] {
        put(
            &n.join(name),
            format!("31 {} 020203\n", stamp()).as_bytes(),
            0o600,
        );
    }
    put(
        &n.join("sec"),
        format!("51 {} ipc0 0c08/3 0244044d656e75\n", stamp()).as_bytes(),
        0o600,
    );
    secondary(root, 5, 9, false);
    for name in ["command", "home_request_v1", "inbox"] {
        let path = std::ffi::CString::new(n.join(name).as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: path is a NUL-terminated child of this test's private directory.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    }
    let fd = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(n.join("command"))
        .unwrap();
    (entry, fd)
}
