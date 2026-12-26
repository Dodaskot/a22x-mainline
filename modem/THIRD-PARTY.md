# Third-party parts of the modem stack

| Part | Where | Licence |
|---|---|---|
| Access points of 1292 networks | `run/a22x/share/a22x/access-points` in the image, made by `services/carrier-profile/tools/convert_apn.py` from `apns-full-conf.xml` and `carrier_list.textpb` | Android Open Source Project, Apache-2.0 (`NOTICE.access-points` beside it) |
| libdbus 1.x | static, in the programs that use D-Bus; vendored by the crate `libdbus-sys` | AFL-2.1 or GPL-2.0-or-later |
| musl 1.2.5 | static, in all programs | MIT |
| Rust crates | the `Cargo.lock` of each program names version and checksum | MIT or Apache-2.0 |
| Sleep broker `t2-powerd` | [`../tools/a22x-powerd`](../tools/a22x-powerd) | GPL-2.0-or-later, by serlk (Titan 2), changed for the A22x |
| Wi-Fi, Bluetooth and chip drivers | [`../conn`](../conn), `runtime/btmtk-stp` | Samsung's and MediaTek's GPL release A226BXXSBDYA1: GPL-2.0, Wi-Fi Dual BSD/GPL |
| BusyBox | `bin/busybox` in the image | GPL-2.0, Debian [1:1.37.0-6](https://sources.debian.org/src/busybox/1:1.37.0-6/) |
| Nine short command frames of the modem's media interface | `run/a22x/lib/a22x-volte*/media-stock.json` | recorded from the exchange of the stock software with the modem, needed for call sound; no address, number or operator data |
| Touch controller firmware (three files) | `lib/firmware` in the image | Samsung, proprietary, the same files as in v148 |
