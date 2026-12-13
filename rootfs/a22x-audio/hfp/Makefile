# D16 target build. Never infer PipeWire headers, ALSA libraries or the C
# runtime from the host. Invoke as make target-arm64 D16_SYSROOT=/path.
ARM_CC ?= aarch64-linux-gnu-gcc
D16_OUT := build/arm64
export TMPDIR := $(CURDIR)/$(D16_OUT)
D16_SYSROOT ?=
D16_SYS := $(abspath $(D16_SYSROOT))
D16_INCLUDE := $(D16_SYS)/usr/include
D16_LIB := $(D16_SYS)/usr/lib/aarch64-linux-gnu
D16_CRT := $(D16_SYS)/usr/lib/gcc-cross/aarch64-linux-gnu/14
D16_BUILTINS := $(shell $(ARM_CC) -print-file-name=include)
D16_FLAGS = --sysroot=$(D16_SYS) -nostdinc -isystem $(D16_BUILTINS) \
    -isystem $(D16_INCLUDE)/aarch64-linux-gnu -isystem $(D16_INCLUDE) \
    -isystem $(D16_INCLUDE)/pipewire-0.3 -isystem $(D16_INCLUDE)/spa-0.2 \
    -ffile-prefix-map=$(CURDIR)=. -ffile-prefix-map=$(D16_SYS)=/sysroot \
    -fstack-protector-strong -fPIE -std=gnu11 -Wall -Wextra -Werror \
    -O2 -D_FORTIFY_SOURCE=2 -Wdate-time -fno-ident -march=armv8-a
D16_BEGIN = $(D16_LIB)/Scrt1.o $(D16_LIB)/crti.o $(D16_CRT)/crtbeginS.o
D16_LINK = -nostdlib -pie -Wl,--build-id=sha1,-z,now,-z,relro,-z,noexecstack,-z,defs \
    -Wl,--as-needed,--fatal-warnings,--dynamic-linker=/lib/ld-linux-aarch64.so.1 \
    -Wl,-rpath-link=$(D16_LIB),-Map=$@.map $(D16_BEGIN)
D16_END = -Wl,--start-group $(D16_LIB)/libm.so.6 $(D16_LIB)/libc.so.6 \
    $(D16_LIB)/libc_nonshared.a $(D16_LIB)/ld-linux-aarch64.so.1 \
    $(D16_CRT)/libgcc.a $(D16_LIB)/libgcc_s.so.1 \
    -Wl,--end-group $(D16_CRT)/crtendS.o $(D16_LIB)/crtn.o
D16_PW = $(D16_LIB)/libpipewire-0.3.so.0
D16_ALSA = $(D16_LIB)/libasound.so.2
D16_SRC = $(D16_LIB)/libsamplerate.so.0

.PHONY: target-arm64 target-sysroot-check
target-arm64: $(D16_OUT)/a22x-hfp-bridge

target-sysroot-check:
	test -n "$(D16_SYSROOT)" && test "$(D16_SYS)" != /
	test -f $(D16_PW) && test -f $(D16_ALSA) && test -f $(D16_SRC)
	test -f $(D16_CRT)/libgcc.a && test -f $(D16_INCLUDE)/pipewire-0.3/pipewire/pipewire.h
	mkdir -p $(D16_OUT)

$(D16_OUT)/%.target.o: %.c media.h pcm.h | target-sysroot-check
	$(ARM_CC) $(D16_FLAGS) -MD -MF $@.d -c $< -o $@

$(D16_OUT)/a22x-hfp-bridge: $(addprefix $(D16_OUT)/,bridge.target.o media.target.o hardware.target.o)
	$(ARM_CC) $(D16_LINK) $^ $(D16_PW) $(D16_ALSA) $(D16_SRC) $(D16_END) -o $@
