# the meter without a call: the voice streams alone (no speech), microphone level and the idle modem input
A22X_VOICE_REC=/run/a22x-ul1.raw /usr/local/lib/a22x-modem/a22x-voice run earpiece > /run/a22x-meter-voice.txt 2>&1 &
V=$!
sleep 3
cd /usr/local/lib/a22x-volte && python3 -c "
import meter
mic, dl, conn = meter.measure()
print('microphone: rms %.0f peak %d | from the modem: rms %.0f peak %d | UL1 input %#x' % (mic[0], mic[1], dl[0], dl[1], conn))"
kill $V; sleep 1; ls -la /run/a22x-ul1.raw | cut -c1-60
