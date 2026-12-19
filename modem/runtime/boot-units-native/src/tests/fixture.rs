// SPDX-License-Identifier: GPL-2.0-or-later
// Test-only .12 units. Reuse existing templates. Only small units absent
// from the source tree are literal public fixture data.
pub(super) const FILES: &[(&str, &[u8])] = &[
    ("a22x-binding.service", include_bytes!("../../../portable/units/a22x-binding.service")),
    ("a22x-charger-mode.service", br#"[Unit]
Description=A22x charging screen while the phone is off
After=local-fs.target
[Service]
Environment=A22X_RUNTIME=/run/a22x
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh /run/a22x/lib/a22x-modem/charger-mode.sh start
ExecStop=/bin/sh /run/a22x/lib/a22x-modem/charger-mode.sh stop
[Install]
WantedBy=multi-user.target
"#),
    ("a22x-conn.service", br#"[Unit]
Requires=a22x-binding.service
After=a22x-binding.service
Description=a22x connectivity (CONSYS + Wi-Fi)
Before=NetworkManager.service
After=systemd-modules-load.service

[Service]
Environment=A22X_RUNTIME=/run/a22x
Type=oneshot
RemainAfterExit=yes
ExecStart=/run/a22x/conn/conn-start.sh

[Install]
WantedBy=multi-user.target
"#),
    ("a22x-deep-sleep.service", br#"[Unit]
Description=A22x deep sleep
After=a22x-modem.service
Before=t2-powerd.service
[Service]
Environment=A22X_RUNTIME=/run/a22x
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh /run/a22x/lib/a22x-modem/a22x-deep-sleep boot
[Install]
WantedBy=multi-user.target
"#),
    ("a22x-ims-net.service", include_bytes!("../../../portable/units/a22x-ims-net.service")),
    ("a22x-modem.service", include_bytes!("../../../portable/units/a22x-modem.service")),
    ("a22x-modemd.service", include_bytes!("../../../portable/profiles/mm-inbox-v2/a22x-modemd.service")),
    ("a22x-ofono-native.service", include_bytes!("../../../portable/units/a22x-ofono-native.service.in")),
    ("a22x-ofono.service", include_bytes!("../../../portable/units/a22x-ofono.service")),
    ("a22x-provision.service", include_bytes!("../../../portable/units/a22x-provision.service")),
    ("a22x-select.service", include_bytes!("../../../portable/units/a22x-select.service")),
    ("a22x-sim.service", include_bytes!("../../../portable/units/a22x-sim.service")),
    ("a22x-sim2-kick.service", include_bytes!("../../../portable/units/a22x-sim2-kick.service")),
    ("a22x-sim2-kick.timer", include_bytes!("../../../portable/units/a22x-sim2-kick.timer")),
    ("a22x-sms-store.service", include_bytes!("../../../portable/profiles/mm-inbox-v2/a22x-sms-store.service")),
    ("a22x-sram.service", br#"[Unit]
Description=A22x reset markers: an unexpected reset returns to normal boot
DefaultDependencies=no
After=local-fs.target
Before=sysinit.target

[Service]
Environment=A22X_RUNTIME=/run/a22x
Type=oneshot
RemainAfterExit=yes
ExecStart=/run/a22x/conn/a22x-sram normal

[Install]
WantedBy=sysinit.target
"#),
    ("a22x-uapi.service", include_bytes!("../../../portable/units/a22x-uapi.service")),
    ("a22x-usbnet.service", br#"[Unit]
Description=A22x USB network
After=sysinit.target
Before=multi-user.target

[Service]
Environment=A22X_RUNTIME=/run/a22x
ExecStart=/run/a22x/conn/a22x-usbnet.sh
Restart=always
RestartSec=2

[Install]
WantedBy=multi-user.target
"#),
    ("a22x-wmt-launcher.service", br#"[Unit]
Description=a22x WMT launcher (answers CONSYS patch requests)

[Service]
Environment=A22X_RUNTIME=/run/a22x
ExecStart=/run/a22x/conn/a22x-wmt serve
Restart=on-failure
"#),
    ("t2-powerd.service", br#"[Unit]
Description=A22x sleep (t2-powerd)
After=multi-user.target a22x-modem.service
[Service]
Environment=A22X_RUNTIME=/run/a22x
ExecStart=/run/a22x/bin/t2-powerd -f
# as for systemd-suspend in the a22x images: the sleep is entered on CPU0, the one the firmware wakes first
CPUAffinity=0
Restart=on-failure
RestartSec=5
[Install]
WantedBy=multi-user.target
"#),
];
