"""SDP negotiation for incoming calls."""
import re
import call_out as co


def answer_sdp(ims, offer, ready):
    """Our SDP answer: the first AMR codec of the offer with its parameters, DTMF events of the same clock, and the
    QoS precondition lines when the offer has them (local resources: ready or not yet)."""
    pts, maps, pt = co.audio_codec(offer)
    fmtp = dict(re.findall(r'^a=fmtp:(\d+) ([^\r\n]+)', offer, re.M))
    rate = '16000' if maps[pt].upper().startswith('AMR-WB') else '8000'
    ev = next((p for p in pts if maps.get(p, '').lower() == 'telephone-event/' + rate), None)
    bw = re.search(r'^b=AS:(\d+)', offer, re.M)
    s = ('v=0\r\no=- %d %d IN IP6 %s\r\ns=-\r\nc=IN IP6 %s\r\nt=0 0\r\nm=audio %d RTP/AVP %s\r\n' % (ims.sdp_id, ims.sdp_ver, ims.me, ims.me, co.RTP, ' '.join(x for x in (pt, ev) if x)) +
         ('b=AS:%s\r\n' % bw.group(1) if bw else '') + 'a=rtpmap:%s %s\r\n' % (pt, maps[pt]) + ('a=fmtp:%s %s\r\n' % (pt, fmtp[pt]) if pt in fmtp else '') +
         ('a=rtpmap:%s telephone-event/%s\r\na=fmtp:%s 0-15\r\n' % (ev, rate, ev) if ev else '') + 'a=ptime:20\r\na=maxptime:240\r\n')
    ims.sdp_ver += 1
    if 'a=des:qos' in offer:
        their = 'sendrecv' if re.search(r'^a=curr:qos local sendrecv', offer, re.M) else 'none'
        s += ('a=curr:qos local %s\r\na=curr:qos remote %s\r\na=des:qos mandatory local sendrecv\r\na=des:qos mandatory remote sendrecv\r\n' % ('sendrecv' if ready else 'none', their) +
              ('' if their == 'sendrecv' else 'a=conf:qos remote sendrecv\r\n'))
    return s + 'a=sendrecv\r\n'
