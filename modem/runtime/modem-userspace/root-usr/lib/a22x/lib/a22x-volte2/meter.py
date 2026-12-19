"""Measure the call's sound on the phone itself. The call's capture stream (UL1, kept by a22x-voice) normally records
the microphone; for a few seconds its input is switched to what the modem plays (PCM 2 capture: AFE_CONN21 bit 14,
names of the mt8192 driver that this audio front end uses), then put back. Returns (microphone rms, modem rms)."""
import array, mmap, os, struct, time
REC = '/run/a22x-ul1.raw'
def rms_tail(seconds):
    n = int(seconds * 48000) * 4; size = os.path.getsize(REC)
    with open(REC, 'rb') as f:
        f.seek(max(0, size - n) & ~3); d = array.array('h'); d.frombytes(f.read()[:n & ~3])
    left = d[0::2]
    return (sum(x * x for x in left) / max(1, len(left))) ** 0.5, max((abs(x) for x in left), default=0)
def measure():
    fd = os.open('/dev/mem', os.O_RDWR | os.O_SYNC); m = mmap.mmap(fd, 0x1000, offset=0x11210000)
    rd = lambda o: struct.unpack_from('<I', m, o)[0]; wr = lambda o, v: struct.pack_into('<I', m, o, v)
    time.sleep(2.5); mic = rms_tail(2)
    old = rd(0x470)
    try:
        wr(0x470, 1 << 14); time.sleep(4.5); dl = rms_tail(4)
    finally:
        wr(0x470, old)
    return mic, dl, old

def beep_file(path='/run/a22x-beep.raw', seconds=60):
    """A 1 kHz tone, 0.4 s on and 0.4 s off, 48 kHz stereo."""
    import math
    on = array.array('h', [int(9000 * math.sin(2 * math.pi * 1000 * i / 48000)) for i in range(19200) for _ in (0, 1)])
    off = array.array('h', [0] * 38400)
    with open(path, 'wb') as f:
        for _ in range(int(seconds / 0.8)):
            f.write(on.tobytes()); f.write(off.tobytes())
    return path

def inject(on):
    """Mix the playback stream (DL1) into what the modem sends to the other side: AFE_CONN7 (0x420) bit 5 (DL1_CH1),
    next to the microphone's bit 3 that the call route sets."""
    fd = os.open('/dev/mem', os.O_RDWR | os.O_SYNC); m = mmap.mmap(fd, 0x1000, offset=0x11210000)
    v = struct.unpack_from('<I', m, 0x420)[0]
    struct.pack_into('<I', m, 0x420, (v | 1 << 5) if on else (v & ~(1 << 5)))
    return v
