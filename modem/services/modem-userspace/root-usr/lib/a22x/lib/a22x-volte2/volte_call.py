#!/usr/bin/env python3
"""One outgoing VoLTE call, run by a22x-modemd for a call the user dials.

    volte_call.py NUMBER        the call; lines on stdout tell its state, "hangup" on stdin (or SIGTERM) ends it
    volte_call.py --deregister  take a registration off that an interrupted call has left

The phone registers in IMS for this call only and takes the registration off afterwards: calls to the phone keep
arriving the ordinary way, which is the one that works. While registered a mark file exists, so that a registration
left by a crash or a reboot can be taken off later (the network would send calls to it for two hours otherwise).

Lines on stdout:  registered | progress | ringing | active | ended WHY | fallback WHY
"fallback" (exit code 3): the call did not reach anybody over IMS; the caller dials it the ordinary way.
Everything else (SIP outline, the modem's verdicts) goes to /run/a22x-volte-call.txt, root only."""
import os, random, re, select, signal, sys, time
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
MARK = '/var/lib/a22x-modem/volte-registered'
LOG = '/run/a22x-volte-call.txt'
# country code of the SIM's home network, for numbers dialled in the national form
COUNTRY = {'262': '49', '255': '380', '260': '48', '232': '43', '228': '41', '204': '31', '208': '33', '222': '39',
           '234': '44', '214': '34', '230': '420', '206': '32', '238': '45', '240': '46', '216': '36', '226': '40'}
# final answers after which the ordinary way is tried, unless the other phone has rung already
RETRY = {380, 403, 408, 415, 420, 421, 488, 500, 501, 502, 503, 504, 580, 606}
ENDED = {486: 'busy', 600: 'busy', 603: 'declined', 404: 'no-such-number', 484: 'no-such-number', 604: 'no-such-number',
         480: 'unavailable', 487: 'local'}

ctl = sys.stdout
def say(*a):
    try:
        print(*a, file=ctl, flush=True)
    except (OSError, ValueError):
        pass                                    # the caller is gone; the call is ended all the same

def mark(on):
    try:
        if on:
            open(MARK, 'w').close()
        elif os.path.exists(MARK):
            os.unlink(MARK)
    except OSError as e:
        print('mark:', e)

def full_number(number, imsi):
    """The number in the international form IMS wants, or None (short codes, service codes: the ordinary way)."""
    n = ''.join(c for c in number if c in '+0123456789')
    if n != number or '+' in n[1:]:
        return None
    if n.startswith('+'):
        return n if len(n) >= 9 else None
    if n.startswith('00'):
        return '+' + n[2:] if len(n) >= 10 else None
    if n.startswith('0') and len(n) >= 7 and imsi[:3] in COUNTRY:
        return '+' + COUNTRY[imsi[:3]] + n[1:]
    return None

class Hangup:
    """The caller's wish to end the call: a line on stdin, the end of stdin, or SIGTERM."""
    def __init__(self):
        self.asked = False
        signal.signal(signal.SIGTERM, lambda *a: setattr(self, 'asked', True))
        signal.signal(signal.SIGINT, lambda *a: setattr(self, 'asked', True))
    def __bool__(self):
        if not self.asked and not sys.stdin.closed:
            try:
                if select.select([sys.stdin], [], [], 0)[0]:
                    self.asked = True       # any line, or the pipe closed
            except (OSError, ValueError):
                self.asked = True
        return self.asked

def call(number_given):
    from ims import Ims, header, headers, status
    import call_out as co, volte_in as vi
    hang = Hangup(); t_start = time.time()
    if not os.path.exists('/sys/class/net/a22x1/ifalias'):
        say('fallback no-ims-session'); return 3
    registered = media = False; ims = None; number = number_given
    try:
        try:
            ims = Ims()
            number = full_number(number_given, ims.imsi)
            if not number:
                say('fallback not-a-full-number'); return 3
            co.ims_state(False); ims.register(); registered = True; mark(True); co.ims_state(True)
        except Exception as e:
            print('registration:', type(e).__name__, e)
            say('fallback no-registration'); return 3
        say('registered'); print('registered in %.1f s' % (time.time() - t_start))
        ims.sdp_id, ims.sdp_ver = random.getrandbits(31), 2
        cid, tag = '%x@a22x' % random.getrandbits(64), '%x' % random.getrandbits(32)
        first_route = ['<sip:[%s]:%d;lr>' % (ims.pcscf, ims.p_ps)] + ims.routes
        target = 'tel:' + number
        def req(method, uri, n, extra='', body='', to_tag='', route=None, branch=None):
            return ('%s %s SIP/2.0\r\nVia: SIP/2.0/UDP [%s]:%d;branch=z9hG4bK%s;rport\r\nMax-Forwards: 70\r\n'
                    % (method, uri, ims.me, ims.pc, branch or '%x' % random.getrandbits(48)) +
                    ''.join('Route: %s\r\n' % r for r in (route or first_route)) +
                    'From: <%s>;tag=%s\r\nTo: <tel:%s>%s\r\nCall-ID: %s\r\nCSeq: %d %s\r\n'
                    % (ims.identity, tag, number, ';tag=' + to_tag if to_tag else '', cid, n, method) +
                    'Contact: %s\r\n' % ims.contact() + extra +
                    'Security-Verify: %s\r\nProxy-Require: sec-agree\r\nRequire: sec-agree\r\nUser-Agent: A22x Debian\r\n' % ims.server +
                    ('Content-Type: application/sdp\r\n' if body else '') + 'Content-Length: %d\r\n\r\n%s' % (len(body), body))
        def reply(r, code=200, text='OK', extra='', body=''):
            ims.answer('SIP/2.0 %d %s\r\n' % (code, text) + ''.join('Via: %s\r\n' % v for v in headers(r, 'Via')) +
                       'From: %s\r\nTo: %s\r\nCall-ID: %s\r\nCSeq: %s\r\n' % (header(r, 'From'), header(r, 'To'), header(r, 'Call-ID'), header(r, 'CSeq')) +
                       extra + ('Content-Type: application/sdp\r\n' if body else '') + 'Content-Length: %d\r\n\r\n%s' % (len(body), body))
        sdp = ('v=0\r\no=- %d 1 IN IP6 %s\r\ns=-\r\nc=IN IP6 %s\r\nt=0 0\r\nm=audio %d RTP/AVP 116 96 111 110\r\nb=AS:49\r\n'
               'a=rtpmap:116 AMR-WB/16000/1\r\na=fmtp:116 mode-change-capability=2;max-red=0\r\n'
               'a=rtpmap:96 AMR/8000/1\r\na=fmtp:96 mode-change-capability=2;max-red=0\r\n'
               'a=rtpmap:111 telephone-event/16000\r\na=fmtp:111 0-15\r\na=rtpmap:110 telephone-event/8000\r\na=fmtp:110 0-15\r\n'
               'a=ptime:20\r\na=maxptime:240\r\na=sendrecv\r\n' % (ims.sdp_id, ims.me, ims.me, co.RTP))
        branch = '%x' % random.getrandbits(48)
        invite = req('INVITE', target, 1,
                     'P-Preferred-Identity: <%s>\r\nP-Preferred-Service: urn:urn-7:3gpp-service.ims.icsi.mmtel\r\n' % ims.identity +
                     'Accept-Contact: *;+g.3gpp.icsi-ref="urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel"\r\n' +
                     'P-Access-Network-Info: %s\r\nSupported: 100rel,timer\r\nSession-Expires: 1800\r\n' % co.pani() +
                     'Allow: INVITE,ACK,CANCEL,BYE,UPDATE,PRACK,OPTIONS\r\n', sdp, branch=branch)
        # the speech path is on by now (the caller starts it with the call), as stock has it on before the call is signalled
        time.sleep(max(0, t_start + 0.7 - time.time()))
        if hang:
            say('ended local'); return 0
        co.call_list(number, 3); co.modem('1611', '03', 5); co.modem('1606', co.M['call_info'].replace('<local>', co.v6(ims.me))); co.modem('1612', '01')
        ims.send(invite); t0 = time.time(); sent, again = 1, 1.0
        final = None; rang = heard = cancelled = stalled = False; cseq = 1; remote = answer = None; d = {}
        while not final:
            now = time.time() - t0
            if not heard and now > again:               # UDP: the INVITE again until anything answers
                if sent >= 4:
                    say('ended local' if hang else 'fallback no-answer-from-network'); return 0 if hang else 3
                ims.send(invite); sent += 1; again = now + 1.5
            if now > 120 and not cancelled:
                hang.asked = True
            if heard and not d and now > 10 and not cancelled:      # accepted by the network, yet nothing comes of it
                ims.send(req('CANCEL', target, 1, branch=branch)); cancelled = stalled = True; t_cancel = time.time(); print('no progress: CANCEL')
            if hang and heard and not cancelled:
                ims.send(req('CANCEL', target, 1, branch=branch)); cancelled = True; t_cancel = time.time(); print('CANCEL sent')
            if cancelled and time.time() - t_cancel > (3 if stalled else 6):
                say('fallback no-progress' if stalled and not hang else 'ended local'); return 3 if stalled and not hang else 0
            r = ims.receive(0.3)
            if not r or header(r, 'Call-ID') != cid:
                continue
            if not r.startswith('SIP/2.0'):
                m = r.split()[0]; body = r.split('\r\n\r\n', 1)[1] if '\r\n\r\n' in r else ''
                print('%.1f s request %s%s' % (now, m, ' with SDP' if body else ''))
                if m == 'UPDATE' and body:
                    reply(r, extra='Contact: %s\r\n' % ims.contact(), body=vi.answer_sdp(ims, body, True))
                    remote, answer = co.sdp_remote(r) or remote, body
                elif m != 'ACK':
                    reply(r)
                continue
            if not header(r, 'CSeq').endswith('INVITE'):
                continue
            heard = True; st = status(r); print('%.1f s %s' % (now, r.split('\r\n')[0][:40]))
            tt = re.search(r'tag=([^;>\s]+)', header(r, 'To'))
            if tt and st < 300:
                rr = [x.strip() for h in headers(r, 'Record-Route') for x in h.split(',')]
                c = re.search(r'<([^>]+)>', header(r, 'Contact'))
                d = {'tag': tt.group(1), 'route': list(reversed(rr)) or None, 'uri': c.group(1) if c else target}
            if co.sdp_remote(r):
                remote, answer = co.sdp_remote(r), r.split('\r\n\r\n', 1)[1]
            if st == 183 and not rang:
                say('progress')
            if st == 180 and not rang:
                rang = True; co.call_list(number, 4); say('ringing')
            if 100 < st < 200 and header(r, 'RSeq') and 'rseq%s' % header(r, 'RSeq') not in d:
                d['rseq%s' % header(r, 'RSeq')] = 1; cseq += 1
                ims.send(req('PRACK', d.get('uri', target), cseq, 'RAck: %s 1 INVITE\r\n' % header(r, 'RSeq'), to_tag=d.get('tag', ''), route=d.get('route')))
            if st >= 200:
                final = st
                if st >= 300:                           # the ACK of a refusal belongs to the INVITE's transaction
                    ims.send(req('ACK', target, 1, to_tag=tt.group(1) if tt else '', branch=branch))
        if final != 200 or not remote:
            print('final answer', final)
            if final == 200:                            # answered without a media description: leave the call
                ims.send(req('ACK', d['uri'], 1, to_tag=d['tag'], route=d['route']))
                ims.send(req('BYE', d['uri'], cseq + 1, to_tag=d['tag'], route=d['route'])); say('ended failed:no-media'); return 0
            if stalled and not hang:
                say('fallback no-progress'); return 3
            if cancelled or hang:
                say('ended local'); return 0
            if final in RETRY and not rang:
                say('fallback answer-%d' % final); return 3
            say('ended ' + ENDED.get(final, 'failed:%d' % final)); return 0
        ack = req('ACK', d['uri'], 1, to_tag=d['tag'], route=d['route']); ims.send(ack)
        if cancelled or hang:                           # answered in the moment of hanging up (or of giving up)
            ims.send(req('BYE', d['uri'], cseq + 1, to_tag=d['tag'], route=d['route'])); say('ended local'); return 0
        co.media_start(ims, *remote, body=answer); media = True; co.call_list(number, 1)
        say('active'); t_talk = time.time()
        # session timer (RFC 4028): when the network leaves the refreshing to us, an UPDATE at half the interval
        final_text = r
        se = re.match(r'(\d+)(?:.*refresher=(\w+))?', header(final_text, 'Session-Expires') or '')
        refresh_at = t_talk + int(se.group(1)) / 2 if se and se.group(2) == 'uac' else None
        print('session timer:', header(final_text, 'Session-Expires') or 'none')
        while True:
            if hang:
                cseq += 1
                try:
                    r = ims.request(req('BYE', d['uri'], cseq, to_tag=d['tag'], route=d['route']), timeout=2)
                    print('BYE:', r.split('\r\n')[0][:30])
                except RuntimeError as e:
                    print('BYE:', e)
                say('ended local'); return 0
            if refresh_at and time.time() > refresh_at:
                cseq += 1; refresh_at = time.time() + int(se.group(1)) / 2
                ims.send(req('UPDATE', d['uri'], cseq, 'Supported: timer\r\nSession-Expires: %s;refresher=uac\r\n' % se.group(1), to_tag=d['tag'], route=d['route']))
                print('%.0f s session refreshed' % (time.time() - t_talk))
            r = ims.receive(0.3)
            if not r or header(r, 'Call-ID') != cid:
                continue
            if r.startswith('SIP/2.0'):
                if header(r, 'CSeq') == '1 INVITE' and status(r) == 200:
                    ims.send(ack)                       # our ACK was lost
                continue
            m = r.split()[0]; body = r.split('\r\n\r\n', 1)[1] if '\r\n\r\n' in r else ''
            print('%.0f s request %s%s' % (time.time() - t_talk, m, ' with SDP' if body else ''))
            if m == 'BYE':
                reply(r); say('ended remote'); return 0
            if m in ('INVITE', 'UPDATE'):
                extra = 'Contact: %s\r\n' % ims.contact()
                if header(r, 'Session-Expires'):
                    extra += 'Require: timer\r\nSession-Expires: %s\r\n' % header(r, 'Session-Expires')
                if body:
                    reply(r, extra=extra, body=vi.answer_sdp(ims, body, True))
                    new = co.sdp_remote(r)
                    held = re.search(r'^a=(sendonly|inactive)', body, re.M)
                    if new and (new != remote or body_codec(body) != body_codec(answer)) and not held:
                        print('media changed'); remote, answer = new, body
                        co.media_start(ims, *remote, body=answer)
                else:
                    reply(r, extra=extra)
            elif m != 'ACK':
                reply(r)
    finally:
        try:
            if media:
                co.media_stop()
            elif registered:
                co.modem('1612', '00')
            if registered:
                co.call_list(number, None); co.modem('1611', '02', 5)
                if ims.deregister():
                    mark(False); print('deregistered')
                else:
                    print('NOT deregistered')
        except Exception as e:
            print('cleanup:', type(e).__name__, e)

def body_codec(body):
    m = re.search(r'^m=audio \d+ \S+ (\d+)', body or '', re.M)
    c = re.search(r'^a=rtpmap:%s (\S+)' % (m.group(1) if m else 'x'), body or '', re.M)
    return (m.group(1) if m else None, c.group(1) if c else None)

def deregister():
    """A registration left behind: a fresh one with Expires 0 takes it off."""
    from ims import Ims
    if not os.path.exists(MARK):
        return 0
    try:
        Ims().register(expires=0); mark(False); print('deregistered'); return 0
    except Exception as e:
        print('deregister:', type(e).__name__, e); return 1

def main():
    global ctl
    if len(sys.argv) < 2:
        print(__doc__); return 2
    ctl = os.fdopen(os.dup(1), 'w')
    log = os.open(LOG, os.O_WRONLY | os.O_CREAT | (os.O_APPEND if sys.argv[1] == '--deregister' else os.O_TRUNC), 0o600)
    os.dup2(log, 1); os.dup2(log, 2); sys.stdout = sys.stderr = os.fdopen(log, 'w', buffering=1)
    print(time.strftime('%H:%M:%S'), 'deregister' if sys.argv[1] == '--deregister' else 'call')
    if sys.argv[1] == '--deregister':
        return deregister()
    try:
        return call(sys.argv[1])
    except Exception as e:
        import traceback; traceback.print_exc()
        say('ended failed:%s' % type(e).__name__); return 1

if __name__ == '__main__':
    sys.exit(main())
