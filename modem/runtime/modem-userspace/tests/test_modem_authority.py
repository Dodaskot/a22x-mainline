"""V1 generation contract between the oFono owner and the MM facade. No radio or host bus."""
import os
import types
import unittest
from gi.repository import GLib

import test_sms_submission as fixture

V = GLib.Variant
INTERFACE = 'org.a22x.ModemAuthority1'
BRIDGE = ':1.30'


class ModemAuthority(unittest.TestCase):
    def setUp(self):
        self.f = fixture.Submission()
        self.f.setUp()
        self.addCleanup(self.f.doCleanups)
        self.d, self.m = d, m = self.f.d, self.f.m
        self.uid, self.owner = os.geteuid(), BRIDGE
        self.d.bus.call_sync = self.daemon
        d.volte_start = lambda _: False
        d.audio = d.cs_hold_capabilities = lambda: None
        self.add_sim2()
        d.authority = m.ModemAuthority(d)
        self.number = {'number': V('s', '5550101')}
        self.fields = V('a{sv}', dict(self.number, text=V('s', 'sample')))
        self.paths = self.f.paths

    def add_sim2(self):
        d, m = self.d, self.m
        obj = m.slot2_objects(m.slot2_sample_now().sample)
        obj[m.MODEM2].update(m.PROPS[m.MODEM2])
        d.sim2.line = d.persim.line = types.SimpleNamespace(objects=obj, bus=d.bus, services=d.persim)

    def daemon(self, name, path, interface, method, args, reply, flags, timeout, cancel):
        self.assertEqual(name, 'org.freedesktop.DBus')
        self.assertEqual(path, '/org/freedesktop/DBus')
        self.assertEqual(interface, name)
        self.assertLessEqual(timeout, 1000)
        if method == 'GetConnectionUnixUser':
            return V('(u)', (self.uid,))
        if method == 'GetNameOwner':
            self.assertEqual(args.unpack(), ('org.ofono',))
            return V('(s)', (self.owner,))
        self.fail(method)

    def snapshot(self):
        r = self.f.request(self.m.ROOT, INTERFACE, 'GetSnapshot')
        self.assertEqual(r.items[0][0], 'ok', r.items)
        version, modems, children = r.items[0][1]
        self.assertEqual(version, 1)
        return modems, children

    def invoke(self, slot, generation, member, *values, target=None):
        path = self.paths[slot]
        args = V('(otosav)', (path, generation, target or path, member, list(values)))
        return self.f.request(self.m.ROOT, INTERFACE, 'Invoke', args)

    def refuse(self, expected, *args, **kwargs):
        old = list(self.f.writes)
        r = self.invoke(*args, **kwargs)
        self.assertEqual(len(r.items), 1)
        self.assertEqual(r.items[0][0], expected)
        self.assertEqual(old, self.f.writes)

    def test_uid_owner_and_inactive_name(self):
        seq = self.snapshot()[0][self.m.MODEM][2]
        self.uid += 1
        self.assertEqual(self.f.request(self.m.ROOT, INTERFACE, 'GetSnapshot').items[0][0], 'Unauthorized')
        self.refuse('Unauthorized', 0, seq, 'Create', self.fields)
        self.uid -= 1
        self.owner = ':1.89'
        self.refuse('Unauthorized', 0, seq, 'Create', self.fields)
        self.owner = BRIDGE
        self.d.owns_bus_name = False
        self.refuse('WrongState', 0, seq, 'Create', self.fields)
        self.assertFalse(self.d.sms)

    def test_generation_changes_only_on_its_line(self):
        mods, children = self.snapshot()
        self.assertFalse(children)
        self.assertEqual(set(mods), set(self.paths))
        for k, path in enumerate(self.paths):
            sim, slot, generation, flags = mods[path]
            self.assertEqual((sim, slot, flags), ((self.m.SIM, self.m.SIM2)[k], k+1, 0x47))
            self.assertGreater(generation, 0)
        self.assertEqual(self.snapshot()[0], mods)
        self.assertFalse([x for x in self.f.signals if x[1] == INTERFACE])
        self.add_sim2()
        changed, _ = self.snapshot()
        self.assertEqual(changed[self.m.MODEM], mods[self.m.MODEM])
        self.assertGreater(changed[self.m.MODEM2][2], mods[self.m.MODEM2][2])
        self.assertEqual([x for x in self.f.signals if x[1] == INTERFACE],
                         [(self.m.ROOT, INTERFACE, 'Changed', ())])
        self.refuse('WrongState', 1, mods[self.m.MODEM2][2], 'Create', self.fields)
        self.d.sim_prev = 'PIN_REQUIRED'
        self.assertNotIn(self.m.MODEM, self.snapshot()[0])
        self.d.sim_prev = 'READY'
        self.assertGreater(self.snapshot()[0][self.m.MODEM][2], mods[self.m.MODEM][2])

    def test_bound_sms_delayed_ack_and_stale_cross_line(self):
        for slot in (0, 1):
            mods, _ = self.snapshot()
            gen = mods[self.paths[slot]][2]
            reply = self.invoke(slot, gen, 'Create', self.fields)
            self.assertEqual(reply.items[0][0], 'ok', reply.items)
            path, = reply.items[0][1][0]
            self.assertEqual(self.snapshot()[1][path], (slot+1, gen, False))
            self.refuse('WrongState', 1-slot, mods[self.paths[1-slot]][2], 'Send', target=path)
            self.refuse('WrongState', slot, gen+1, 'Send', target=path)
            pending = self.invoke(slot, gen, 'Send', target=path)
            self.assertFalse(pending.items)
            self.assertTrue(self.snapshot()[1][path][-1])
            self.assertEqual(self.snapshot()[0][self.paths[slot]][3] & 16, 16)
            self.refuse('InProgress', slot, gen, 'Send', target=path)
            self.f.mark(slot)
            self.f.arrive(slot, 0x0401, fixture.OK)
            self.assertEqual(pending.items, [('ok', ([],))])
            self.assertEqual(self.snapshot()[1][path], (slot+1, gen, False))
            self.refuse('WrongState', slot, gen, 'Send', target=path)

    def test_no_historical_message_or_rebinding(self):
        gen = self.snapshot()[0][self.m.MODEM][2]
        p = self.f.create()
        q = self.f.create()
        self.d.persim.own(q, 0, None)
        self.assertNotIn(q, self.snapshot()[1])
        self.assertIn(p, self.snapshot()[1])
        self.d.blocked = True
        self.assertEqual(self.snapshot(), ({}, {}))
        self.d.blocked = False
        mods, children = self.snapshot()
        self.assertGreater(mods[self.m.MODEM][2], gen)
        self.assertNotIn(p, children)
        self.refuse('WrongState', 0, mods[self.m.MODEM][2], 'Send', target=p)
        self.f.cards[0] += 1
        self.refuse('WrongState', 0, gen, 'Send', target=p)

    def test_republish_between_snapshots_does_not_transfer_child(self):
        gen = self.snapshot()[0][self.m.MODEM2][2]
        p = self.f.create(1)
        self.d.authority.withdraw(1)
        new, children = self.snapshot()
        self.assertGreater(new[self.m.MODEM2][2], gen)
        self.assertNotIn(p, children)
        self.refuse('WrongState', 1, new[self.m.MODEM2][2], 'Send', target=p)
        self.refuse('WrongState', 1, gen, 'Send', target=p)

    def test_replacement_during_dispatch_before_create(self):
        for slot in (0, 1):
            gen = self.snapshot()[0][self.paths[slot]][2]
            original = self.d.persim.create_message
            def swap(*args):
                if slot:
                    self.add_sim2()
                else:
                    self.f.cards[0] += 1
                return original(*args)
            self.d.persim.create_message = swap
            self.refuse('WrongState', slot, gen, 'Create', self.fields)
            self.d.persim.create_message = original
            self.assertFalse(self.d.sms)

    def test_no_implicit_dispatch_or_payload_coercion(self):
        seq = self.snapshot()[0][self.m.MODEM][2]
        self.refuse('InvalidArgs', 0, seq, 'Create', V('s', 'wrong'))
        self.refuse('InvalidArgs', 0, seq, 'Create', self.fields, self.fields)
        self.refuse('InvalidArgs', 0, seq, 'Create', self.fields, target=self.m.MODEM2)
        self.refuse('Unsupported', 0, seq, 'Enable', V('b', True))
        self.refuse('Unsupported', 0, seq, 'Invoke')
        self.refuse('NotFound', 0, seq, 'Start', target='/absent')
        self.refuse('WrongState', 0, 0, 'Create', self.fields)
        bad = V('a{sv}', {'number': V('s', '5550101'), 'text': V('b', False)})
        self.refuse('InvalidArgs', 0, seq, 'Create', bad)
        self.assertFalse(self.d.sms or self.d.calls)

    def test_call_draft_and_release_permission(self):
        slot = 1
        seq = self.snapshot()[0][self.m.MODEM2][2]
        reply = self.invoke(slot, seq, 'CreateCall', V('a{sv}', self.number))
        self.assertEqual(reply.items[0][0], 'ok')
        path, = reply.items[0][1][0]
        self.assertFalse(self.f.writes)
        self.assertEqual(self.snapshot()[1][path], (2, seq, False))
        self.assertEqual(self.invoke(slot, seq, 'Start', target=path).items, [('ok', ([],))])
        self.assertEqual(self.snapshot()[1][path], (2, seq, True))
        self.assertEqual(len(self.f.writes), 1)
        self.assertEqual(self.invoke(slot, seq, 'Hangup', target=path).items, [('ok', ([],))])
        self.assertEqual(len(self.f.writes), 2)
        self.assertFalse(self.snapshot()[1][path][-1])
        # A terminated call has idempotent Hangup and cannot write another release.
        self.assertEqual(self.invoke(slot, seq, 'Hangup', target=path).items, [('ok', ([],))])
        self.assertEqual(len(self.f.writes), 2)

    def test_incoming_call_release_after_unknown_answer(self):
        slot = 0
        seq = self.snapshot()[0][self.m.MODEM][2]
        path = self.d.call_add(1, '5550101', lane=slot)
        self.d.call_state(path, self.d.RINGING_IN, 2)
        self.d.announce(path)
        def lost(command):
            self.f.writes.append(command)
            raise OSError('synthetic completion missing')
        self.d.command = lost
        self.assertEqual(self.invoke(slot, seq, 'Accept', target=path).items[0][0], 'Failed')
        self.refuse('InProgress', slot, seq, 'Accept', target=path)
        self.assertEqual(self.invoke(slot, seq, 'Hangup', target=path).items[0][0], 'Failed')
        self.refuse('InProgress', slot, seq, 'Hangup', target=path)
        self.assertEqual(self.f.writes, ['answer', 'hangup'])

    def test_ussd_generation_and_uncertain_submission_flags(self):
        slot = 1
        path = self.m.MODEM2
        seq = self.snapshot()[0][path][2]
        self.d.sms_uncertain.add(slot)
        self.assertEqual(self.snapshot()[0][path][3], 0x67)
        self.d.sms_uncertain.clear()
        self.d.sec_seen = lambda: True
        self.d.ussi_available = lambda: False
        self.refuse('WrongState', slot, seq, 'Respond', V('s', '1'))
        reply = self.invoke(slot, seq, 'Initiate', V('s', '*101#'))
        self.assertFalse(reply.items)
        self.assertEqual(self.snapshot()[0][path][3], 0x4f)
        self.add_sim2()
        self.assertFalse(self.snapshot()[0][path][3] & 8)
        self.refuse('WrongState', slot, seq, 'Cancel')
        self.d.ussi_tick()
        self.assertEqual(reply.items[0][0], 'WrongState')
        self.assertEqual(len(self.f.writes), 1)
