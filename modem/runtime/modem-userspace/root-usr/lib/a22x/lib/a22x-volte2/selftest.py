"""Without a call: play the beeps through the call's playback stream and measure (1) the stream itself, taken
electrically (UL1 ← DL1), (2) what the microphone hears of the earpiece or the loudspeaker."""
import os, subprocess, sys, time, mmap, struct
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import meter
out = sys.argv[1] if len(sys.argv) > 1 else 'speaker'
beep = meter.beep_file(seconds=30)
v = subprocess.Popen(['/usr/local/lib/a22x-modem/a22x-voice', 'run', out], stdout=open('/run/a22x-selftest-voice.txt', 'w'), stderr=subprocess.STDOUT,
                     env=dict(os.environ, A22X_VOICE_REC=meter.REC, A22X_VOICE_PLAY=beep))
try:
    time.sleep(4)
    def windows(seconds):
        """rms of 0.1 s windows over the last seconds: beeps show as high and low windows"""
        import array
        n = int(seconds * 48000) * 4; size = os.path.getsize(meter.REC)
        f = open(meter.REC, 'rb'); f.seek(max(0, size - n) & ~3); d = array.array('h'); d.frombytes(f.read()[:n & ~3]); left = d[0::2]
        w = [(sum(x * x for x in left[i:i + 4800]) / 4800) ** 0.5 for i in range(0, len(left) - 4800, 4800)]
        return min(w), max(w)
    time.sleep(3); lo, hi = windows(2.5); print('%s: microphone windows rms min %.0f max %.0f' % (out, lo, hi))
    fd = os.open('/dev/mem', os.O_RDWR | os.O_SYNC); m = mmap.mmap(fd, 0x1000, offset=0x11210000)
    old = struct.unpack_from('<I', m, 0x470)[0]; struct.pack_into('<I', m, 0x470, 1 << 5)
    time.sleep(3); lo, hi = windows(2.5); struct.pack_into('<I', m, 0x470, old)
    print('playback stream taken electrically: windows rms min %.0f max %.0f' % (lo, hi))
finally:
    v.terminate()
