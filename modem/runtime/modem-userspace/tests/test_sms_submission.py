"""In-memory SMS transaction tests. No system bus, files, real subscribers or radio commands."""
import importlib.util
import os
from pathlib import Path
import sys
import types
import unittest
from unittest.mock import patch, Mock
from gi.repository import GLib

V = GLib.Variant
LIB = Path(__file__).resolve().parents[1] / 'root-usr/lib/a22x/lib'
CENTRE = bytes.fromhex('07910000000000f0') + bytes(4)
OK = bytes((0,0,0,7))
NO = bytes((0,1,0,8))


class Reply:
    def __init__(self):
        self.items = []

    def return_value(self, value):
        self.items.append(('ok', value.unpack() if value is not None else ()))

    def return_dbus_error(self, name, reason):
        self.items.append((name.split('.')[-1], reason))


class Submission(unittest.TestCase):
    def setUp(self):
        auto = LIB / 'a22x-d17-auto-v1'
        spec = importlib.util.spec_from_file_location('d18_msg', auto / 'a22x-modemd.py')
        self.m = m = importlib.util.module_from_spec(spec)
        with patch.object(sys, 'path', [str(LIB/'a22x-modem'), str(auto/'lib'), *sys.path]):
            spec.loader.exec_module(m)
        self.cards = [3,6]
        self.time = 0.
        self.events = [[], []]
        self.writes, self.signals = [], []
        self.evidence = ('version=2 run_ns=58 channel=195 boundary=5 card_event=6 cs_event=9 '
                         'ps_event=11 epoch=4 events=11 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n')
        m.slot2_sample_now = lambda: m.slot2_v2(self.evidence) if self.cards[1]==6 else None
        m._read_text = lambda p: ('SIM1 READY events=%s sample\n' % self.cards[0]) if p==m.SIM_STATUS else ''
        m._new_events = self.read
        m.open = lambda *a, **k: self.fail('unexpected file access')
        with patch.dict(os.environ, {'A22X_SIM2_AUTOMATIC':'1', 'A22X_PERSIM':'1'}, clear=True):
            self.d = d = m.Modemd()
        self.msg, self.sms = m.I+'.Modem.Messaging',m.I+'.Sms'
        self.paths = (m.MODEM,m.MODEM2)
        d.sim_prev = 'READY'
        d.present = d.owns_bus_name = True
        d.call_seq = d.call1_seq = 0
        d.sms_clock = lambda: self.time
        d.bus = types.SimpleNamespace(unregister_object=lambda _: True)
        d.mms = types.SimpleNamespace(forget=lambda x:None)
        d.sim2.candidate = m.LocalSlot2.witness(m.slot2_sample_now())
        line = types.SimpleNamespace(objects={m.MODEM2:m.PROPS[m.MODEM2]},bus=d.bus,services=d.persim)
        d.sim2.line = d.persim.line = line
        d.export = lambda *args: len(self.d.objects)+1
        d.command = self.writes.append
        d.emit = lambda p,i,n,v:self.signals.append((p,i,n,v.unpack()))
        self.addCleanup(self.end)

    def end(self):
        self.d.outbox.clear()

    def read(self, path, seen, calls, boundary=False):
        self.assertIn(path,(self.m.CALLS,self.m.CALLS1))
        self.assertTrue(calls)
        return [r for r in self.events[int(path==self.m.CALLS1)] if r[0]>seen]

    def request(self, path, iface, method, args=None):
        inv = Reply()
        self.d.call(self.d.bus, ':1.30', path, iface, method, args or V('()',()), inv)
        return inv

    def draft(self, lane=0, **extra):
        props = {'text': V('s','test'), 'number': V('s','+1 555 555 0199')}
        props.update(extra)
        return self.request(self.paths[lane], self.msg, 'Create', V('(a{sv})',(props,)))

    def create(self, lane=0, **extra):
        r = self.draft(lane,**extra)
        self.assertEqual(r.items[0][0], 'ok', r.items)
        return r.items[0][1][0]

    def send(self,p):
        return self.request(p,self.sms,'Send')

    def delete(self,p,lane=0):
        return self.request(self.paths[lane],self.msg,'Delete',V('(o)',(p,)))

    def prop(self,p,key='State'):
        return self.m.PROPS[p][self.sms][key].unpack()

    def arrive(self,lane,cmd,data,kind=None,seq=None):
        if kind is None:kind=2 if cmd==0x040a else 3
        if seq is None:seq=(self.events[lane][-1][0] if self.events[lane] else 0)+1
        self.events[lane].append((seq,(),bytes([cmd>>8,cmd&255,kind])+data))
        self.d.sms_reply(lane,seq,cmd,kind,data)

    def mark(self,lane):
        self.arrive(lane,0x040a,CENTRE)

    def test_create_registers_and_announces_on_owner_only(self):
        for lane in (0,1):
            self.signals.clear()
            p = self.create(lane)
            self.assertIn(p,self.d.objects)
            self.assertEqual(self.prop(p),0)
            self.assertEqual(self.prop(p,'DeliveryState'),0x100)
            self.assertEqual(self.prop(p,'Storage'),0)
            self.assertEqual(self.prop(p,'Number'),'+15555550199')
            self.assertEqual(self.d.persim.messages_on(lane),[p])
            self.assertNotIn(p,self.d.persim.messages_on(1-lane))
            self.assertEqual([x[2] for x in self.signals],['PropertiesChanged','Added'])
            self.assertEqual(self.signals[-1],(self.paths[lane],self.msg,'Added',(p,False)))
        self.assertFalse(self.writes)

    def test_chatty_spacebar_and_malformed_requests(self):
        p = self.create(1, data=V('ay',[]), validity=V('(uv)',(1,V('u',635040))),
                        **{'delivery-report-request':V('b',True)})
        self.assertEqual(self.prop(p,'Validity'),(1,635040))
        self.assertTrue(self.prop(p,'DeliveryReportRequest'))
        reply = self.send(p)
        self.mark(1)
        self.assertTrue(self.writes[-1].startswith('raw1 040101'))
        wire = bytes.fromhex(self.writes[-1].split()[1])
        self.assertEqual(wire[15],0x31)
        self.arrive(1,0x0401,OK)
        self.assertEqual(reply.items,[('ok',())])
        self.assertEqual(self.prop(p,'DeliveryState'),0x100)
        for option,err in [
            ({'number':V('s','1+2')},'InvalidArgs'), ({'text': V('s','')},'InvalidArgs'),
            ({'number':V('u',12)},'InvalidArgs'), ({'number':V('s','12abc34')},'InvalidArgs'),
            ({'data':V('ay',[10])},'InvalidArgs'), ({'data':V('ay',[10]),'text':V('s','')},'Unsupported'),
            ({'validity':V('(uv)',(2,V('u',1)))},'Unsupported'), ({'validity':V('(uv)',(1,V('i',1)))},'InvalidArgs'),
            ({'validity':V('(uv)',(1,V('u',0)))},'InvalidArgs'), ({'delivery-report-request':V('u',1)},'InvalidArgs'),
            ({'class':V('i',1)},'Unsupported')]:
            self.assertEqual(self.draft(0,**option).items[0][0],err)
        self.assertEqual(len(self.d.sms),1)

    def test_rejection_is_not_received_or_retriable(self):
        for lane in (0,1):
            p = self.create(lane)
            inv = self.send(p)
            self.assertFalse(inv.items)
            self.assertEqual(self.prop(p),4)
            self.assertEqual(self.send(p).items[0][0],'InProgress')
            self.assertEqual(self.delete(p,lane).items[0][0],'InProgress')
            self.mark(lane)
            self.assertFalse(inv.items)
            self.arrive(lane,0x0401,NO)
            self.assertEqual(inv.items[0][0],'Failed')
            self.assertEqual(self.prop(p),0)
            self.assertEqual(self.send(p).items[0][0],'WrongState')
            self.arrive(lane,0x0401,OK)
            self.assertEqual(len(inv.items),1)
            self.assertEqual(self.prop(p),0)
            self.assertEqual(self.delete(p,1-lane).items[0][0],'InvalidArgs')
            self.assertEqual(self.delete(p,lane).items,[('ok',())])
            self.assertEqual(self.delete(p,lane).items[0][0],'NotFound')
        self.assertEqual(len(self.writes),4)

    def test_wrong_lane_stale_duplicate_and_early_ack(self):
        self.events[1].append((10,(),b''))
        p = self.create(1)
        r = self.send(p)
        self.assertEqual(self.writes,['raw1 040a02'])
        self.d.sms_reply(1,10,0x040a,2,CENTRE)
        self.arrive(1,0x0401,OK)
        self.arrive(0,0x040a,CENTRE)
        self.arrive(1,0x040a,CENTRE,3)
        self.assertEqual(len(self.writes),1)
        self.mark(1)
        self.assertEqual(len(self.writes),2)
        self.mark(1)
        self.d.send_next()
        self.arrive(0,0x0401,OK)
        self.arrive(1,0x0401,OK,2)
        self.assertFalse(r.items)
        self.assertEqual(len(self.writes),2)
        self.arrive(1,0x0401,OK)
        self.assertEqual(r.items,[('ok',())])
        self.assertEqual((self.prop(p),self.prop(p,'MessageReference')),(5,7))

    def test_multipart_and_mixed_lanes(self):
        p,q = self.create(1,text=V('s','Д'*140)), self.create()
        a,b = self.send(p), self.send(q)
        self.assertFalse(a.items or b.items)
        self.mark(1)
        for seq in (2,3):
            self.arrive(1,0x0401,OK,seq=seq)
            self.d.sms_reply(1,seq,0x0401,3,OK)
            self.assertEqual(self.prop(p),4)
            self.assertFalse(a.items or b.items)
        self.arrive(1,0x0401,OK)
        self.assertEqual(a.items,[('ok',())])
        self.assertFalse(b.items)
        self.assertEqual(self.writes[-1],'raw 040a02')
        self.mark(0)
        self.arrive(0,0x0401,OK)
        self.assertEqual(b.items,[('ok',())])
        self.assertEqual([w.split()[0] for w in self.writes],['raw1']*4+['raw']*2)
        self.assertFalse(self.d.outbox)

    def test_timeout_cannot_complete_a_following_submission(self):
        p,q = self.create(1),self.create(1)
        first,second = self.send(p),self.send(q)
        self.mark(1)
        self.time = 30.
        self.d.sms_expire()
        self.arrive(1,0x0401,OK)
        for reply in (first,second):
            self.assertEqual([v[0] for v in reply.items],['Timeout'])
        self.assertFalse(self.d.outbox)
        self.assertEqual(self.send(p).items[0][0],'WrongState')
        self.assertEqual(self.send(self.create(1)).items[0][0],'WrongState')
        self.assertEqual(len(self.writes),2)

    def test_change_during_queue_cannot_redirect(self):
        p,q = self.create(1),self.create()
        first,second = self.send(p),self.send(q)
        self.mark(1)
        self.cards[0]+=1
        self.arrive(1,0x0401,OK)
        self.assertEqual(first.items,[('ok',())])
        self.assertEqual(second.items[0][0],'WrongState')
        self.assertEqual(self.prop(q),0)
        self.assertEqual(len(self.writes),2)
        self.assertFalse(self.d.outbox)

    def test_changed_card_before_centre_reply(self):
        p = self.create(0)
        r = self.send(p)
        self.cards[0]+=1
        self.mark(0)
        self.assertEqual(r.items[0][0],'Aborted')
        self.assertEqual(len(self.writes),1)
        self.assertFalse(self.d.outbox)
        self.assertIsNone(self.d.centre)

    def test_store_unknown_and_absent_card(self):
        p = self.create()
        self.assertEqual(self.request(p,self.sms,'Store',V('(u)',(2,))).items[0][0],'Unsupported')
        self.d.sim_prev='PIN_REQUIRED'
        self.assertEqual(self.draft().items[0][0],'WrongState')
        self.assertEqual(self.send(p).items[0][0],'WrongState')
        self.cards[1] = None
        self.assertEqual(self.draft(1).items[0][0],'WrongState')
        self.assertFalse(self.writes)

    def test_after_submission_loss_never_advances_queue(self):
        p = self.create(1)
        r = self.send(p)
        self.mark(1)
        self.cards[1]=None
        self.arrive(1,0x0401,OK)
        self.assertEqual(r.items[0][0],'Aborted')
        self.assertEqual(self.prop(p),0)
        self.cards[1]=6
        self.assertEqual(self.send(p).items[0][0],'WrongState')
        self.assertEqual(len(self.writes),2)

    def test_modem_rejection_only_matches_stage(self):
        p = self.create()
        r = self.send(p)
        self.arrive(0,0x8001,bytes([4,1,1,1,0]))
        self.assertFalse(r.items)
        self.arrive(0,0x8001,bytes([4,10,2,1,0]))
        self.assertEqual(r.items[0][0],'Failed')
        self.assertEqual(self.prop(p),0)
        self.assertFalse(self.d.outbox)

    def test_partial_or_busy_write_is_never_replayed(self):
        for result in (OSError(16,'busy'),2):
            mock = Mock(side_effect=result if isinstance(result,Exception) else None,return_value=result)
            with patch.object(self.m.os,'open',return_value=12), patch.object(self.m.os,'write',mock), \
                 patch.object(self.m.os,'close') as close:
                with self.assertRaises(OSError):
                    self.m.Modemd.command(self.d,'raw1 04010100')
                self.assertEqual(mock.call_count,1)
                close.assert_called_once_with(12)

    def test_uncertain_write_and_missing_reader(self):
        p=self.create()
        self.d.call_seq=None
        self.assertEqual(self.send(p).items[0][0],'Aborted')
        self.assertFalse(self.writes)
        self.d.call_seq=0
        q=self.create()
        r=self.send(q)
        self.d.command=Mock(side_effect=OSError(5,'uncertain'))
        self.mark(0)
        self.assertEqual(r.items[0][0],'Aborted')
        self.assertEqual(self.send(q).items[0][0],'WrongState')
        self.d.command.assert_called_once()
        self.assertEqual(self.prop(q),0)


if __name__ == '__main__':
    unittest.main(verbosity=2)
