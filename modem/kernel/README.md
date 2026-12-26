# a22x_modem.ko

The modem driver of the BOOT image v149 (internal number n141), GPL-2.0-only: one module, a platform driver of the
device tree node `mediatek,mddriver`. It starts the modem of the MT6833 in the stages the starter `a22x-modem` asks
for, and offers signalling (CCCI, SIPC), mobile data (DPMAIF), IMS and call audio to the services in
[../services](../services).

It holds no data of a phone: the modem's own files (NV) are read by the starter from the phone's partitions and handed
over at each start; addresses come from the device tree and the bootloader's tags; the module never writes a modem or
calibration partition.

## Build

Kernel: [linux-a22x](https://github.com/Dodaskot/linux-a22x), tag `a22x-boot-kernel16609`
(`arch/arm64/configs/a22x_16609.config`), LLVM 23.1.1.

```sh
make -C linux O=out ARCH=arm64 LLVM=1 LOCALVERSION=-camid-r1-e4bt M=$PWD modules
```

Built from exactly these files, the module equals the one in the image in every section except `.debug_line` and the
build id (the debug data holds checksums of the source files, and licence tags were added to 27 of them afterwards).

Parts of `q0_ctl`, `nvsvc.inc` and `lktags.inc` come from MediaTek's GPL kernel sources and from serlk's Titan 2 work;
the files name their authors.
