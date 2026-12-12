"""Use only reserved synthetic addresses from D13's original test fixtures."""
from contextlib import ExitStack, redirect_stdout
from io import StringIO
import unittest

import ims
from reginfo import RegInfo
from test_reginfo import AOR, CONTACT, OTHER, contact, doc, reg, ended
from test_reg_event import notify
from test_binding_detail import begin, sequence, expected
from test_refresh_mt import A, Fixture, response


LOCAL = '<' + CONTACT + '>'
PORT = '<' + OTHER + '>'
OFFSITE = '<' + CONTACT.replace('::1', '::2') + '>'
UDP = CONTACT + ';transport=UDP'
DECIMAL = CONTACT.replace(':5062', ':05062')
PROFILE = 'reg-event binding profile '
SHAPE = r'(?:absent|decimal|format|other|params|port|udp)'
SET = rf'(?:none|{SHAPE}(?:\+{SHAPE}){{0,6}})'
PATTERN = rf'{PROFILE}scope=(?:full|partial) active={SET} ended={SET}'


def reply(*others, own=LOCAL, life=600):
    fields = ['SIP/2.0 200 Fixture', f'Contact: {own};expires={life}']
    return '\r\n'.join([*fields, *('Contact: '+item for item in others), '', ''])


def evaluate(message, observe=None):
    out = StringIO()
    with redirect_stdout(out):
        opts = {'observe':observe} if observe else {}
        life = ims.binding_lifetime(message, LOCAL, 7200, **opts)
    return life, out.getvalue().strip()


def mixed(first=UDP, second=OTHER, terminated=False, version=0, scope='full'):
    row1 = contact(first)
    row2 = ended(second, 'c2') if terminated else contact(second, 'c2')
    return doc(reg(row1 + row2), version=version, scope=scope)


def renew(test, case, extra):
    """Deliver one matched final REGISTER response inside the synthetic incoming call."""
    out = StringIO()
    with ExitStack() as stack, redirect_stdout(out):
        fixture = Fixture(stack, case)
        p = fixture.peer
        finals = []

        def finish(packet, delay, code=200, leg=None):
            test.assertEqual(code, 200)
            p.final_at = p.clock.now + delay
            binding = 'Contact: ' + ims.header(packet.message, 'Contact') + ';expires=600\r\n'
            payload = response(packet.message, code, binding + extra)
            p.grant = packet.leg, payload
            p.schedule(leg or packet.leg, delay, payload)
            finals.append(code)

        p.final = finish
        fixture.run()
        test.assertEqual(finals, [200])
        test.assertEqual([ttl for _, ttl in fixture.renewals], [600])
        test.assertTrue(fixture.service.registered)
        test.assertEqual(fixture.events.count(['ended', 'remote']), 1)
        lines = [call.args[0] for call in A.log.call_args_list if call.args]
        test.assertEqual(lines.count('registration refreshed for 600 s'), 1)
    old = [s for s in out.getvalue().splitlines() if s.startswith('registration bindings:')]
    new = [s for s in lines if s.startswith('registration peer ')]
    return old, new


class Controls(unittest.TestCase):
    def test_equal_counts_cannot_distinguish_expired_foreign_or_unparseable(self):
        for item in (PORT+';expires=0', PORT+';expires=180', OFFSITE+';expires=999',
                     '<sip:alias@example.invalid>;expires=600', 'unconfirmed'):
            self.assertEqual(evaluate(reply(item)), (600, 'registration bindings: local=1 other=1'))
        self.assertEqual(evaluate(reply()), (600, 'registration bindings: local=1 other=0'))

    def test_mixed_without_any_confirmed_active_alternate(self):
        # A uniformly shaped REGISTER may be followed by multiple different NOTIFY shapes.
        for body in (mixed(), mixed(terminated=True), mixed('tel:fixture', CONTACT.lower()),
                     doc(reg(ended(UDP) + ended(OTHER, 'c2'))),
                     doc(reg(contact(UDP) + contact(OTHER, 'c2')) +
                         reg(contact(), 'sip:alias@example.invalid', rid='r2'))):
            report = RegInfo(AOR, CONTACT)
            self.assertEqual(report.apply(body), 'unknown')
            self.assertEqual(report.detail.value, 'full-uri-mixed')
            self.assertIsNone(report.binding_event)
            self.assertFalse(report.active)
        precise = RegInfo(AOR, CONTACT)
        self.assertEqual(precise.apply(mixed(CONTACT)), 'active')
        self.assertIsNone(precise.detail)

    def test_numeric_port_divergence(self):
        # REGISTER compares port numbers. RegInfo compares the spelling of the port.
        self.assertEqual(evaluate(reply(PORT+';expires=300', own='<'+DECIMAL+'>')),
                         (600, 'registration bindings: local=1 other=1'))
        report = RegInfo(AOR, CONTACT)
        self.assertEqual(report.apply(mixed(DECIMAL, CONTACT.lower())), 'unknown')
        self.assertEqual(report.detail.value, 'full-uri-mixed')
        self.assertEqual(report.apply(mixed(CONTACT, CONTACT.lower(), version=1)), 'active')

    def test_transport_added_only_in_notification(self):
        self.assertEqual(evaluate(reply(PORT+';expires=300'))[0], 600)
        report = RegInfo(AOR, CONTACT)
        self.assertEqual(report.apply(mixed()), 'unknown')
        self.assertEqual(report.detail.value, 'full-uri-mixed')
        with self.assertRaisesRegex(ValueError, 'parameters unconfirmed'):
            evaluate(reply(PORT+';expires=300', own='<'+UDP+'>'))

    def test_equal_ipv6_text_variants_are_recognized(self):
        expanded = 'SIP:Alice@[2001:0DB8:0:0:0:0:0:1]:5062'
        self.assertEqual(evaluate(reply(own='<'+expanded+'>'))[0], 600)
        self.assertEqual(RegInfo(AOR, CONTACT).apply(mixed(expanded)), 'active')

    def test_matching_partial_can_resolve_unknown_without_a_new_dialog(self):
        peer, sub, seen = begin()
        sub.handle(notify(sub, body=mixed()), 2)
        self.assertEqual(sub.direction, 'unknown')
        sub.handle(notify(sub, cseq=2, body=doc(reg(contact(event='refreshed')), 1, 'partial')), 3)
        self.assertEqual(sub.direction, 'active')
        self.assertIsNone(sub.loss_event)
        self.assertEqual(len(peer.sent), 1)

    def test_two_counter_lines_per_positive_refresh(self):
        for case in ('old-cancel', 'rekey-new'):
            for other in (0, 1):
                extra = f'Contact: {OFFSITE};expires=200\r\n' if other else ''
                lines, _ = renew(self, case, extra)
                self.assertEqual(lines, [f'registration bindings: local=1 other={other}']*2)


class Diagnostic(unittest.TestCase):
    def test_single_diagnostic_per_positive_refresh(self):
        for case in ('old-cancel','rekey-new'):
            for extra, expected in [('', 'none ttl=unknown'),
                                    (f'Contact: {OFFSITE};expires=200\r\n', 'different ttl=shorter')]:
                _, lines = renew(self, case, extra)
                self.assertEqual(lines, ['registration peer kind='+expected])

    def test_other_contact_does_not_override_local_expiry(self):
        examples = [
            ((), 'none ttl=unknown'),
            ((PORT+';expires=0',), 'port ttl=zero'),
            ((PORT+';expires=180',), 'port ttl=shorter'),
            ((PORT+';expires=600',), 'port ttl=equal'),
            ((OFFSITE+';expires=600',), 'different ttl=equal'),
            ((PORT+';expires=999',), 'port ttl=longer'),
            ((PORT+';expires=100;expires=500',), 'port ttl=unknown'),
            ((PORT+';expires=4294967296',), 'port ttl=unknown'),
            ((PORT+';expires=30.5',), 'port ttl=unknown'),
            ((PORT+';name="x,y;expires=90"',), 'port ttl=unknown'),
            ((PORT+';name="x,y;expires=90";expires=70',), 'port ttl=shorter'),
            ((PORT.replace('5072','70000')+';expires=30',), 'format ttl=unknown'),
            (('<sip:alias@example.invalid>;expires=300',), 'format ttl=unknown'),
            (('unconfirmed',), 'format ttl=unknown'),
            ((OFFSITE, PORT), 'multiple ttl=unknown'),
        ]
        for i, (args, category) in enumerate(examples):
            with self.subTest(case=i):
                seen = []
                message = reply(*args)
                self.assertEqual(evaluate(message, seen.append),
                                 (600, 'registration bindings: local=1 other=%d' % len(args)))
                self.assertEqual(seen, ['registration peer kind='+category])

    def test_mixed_active_ended_ambiguity(self):
        for body, detail in [(mixed(), 'active=port+udp ended=none'),
                             (mixed(terminated=True), 'active=udp ended=port'),
                             (mixed(DECIMAL, CONTACT.lower()), 'active=decimal+other ended=none'),
                             (mixed('tel:fixture', CONTACT.lower()), 'active=format+other ended=none'),
                             (mixed(CONTACT.rsplit(':',1)[0], CONTACT+';opaque=x'),
                              'active=absent+params ended=none'),
                             (doc(reg(ended(OTHER) + ended(UDP, 'c2'))), 'active=none ended=port+udp')]:
            peer, sub, _ = begin()
            observations = []
            peer.registration_observer = observations.append
            sub.handle(notify(sub, body=body), 2)
            self.assertEqual(observations, [PROFILE+'scope=full '+detail])
            self.assertRegex(observations[0], '^'+PATTERN+'$')
            self.assertEqual(sub.direction, 'unknown')
            self.assertIsNone(sub.loss_event)
            self.assertEqual(sequence(body), expected())

    def test_invalid_stale_foreign_and_partial(self):
        peer, sub, _ = begin()
        observations = []
        peer.registration_observer = observations.append
        first = notify(sub, body=mixed())
        sub.handle(first, 2)
        sub.handle(first, 3)
        for n, body in enumerate([mixed(version=1), mixed(terminated=True,version=0),
                                  '<broken>', '', doc(reg(ended(OTHER),'sip:other@example.invalid'),2,'partial'),
                                  doc(reg(ended(OTHER)),3,'partial')], 2):
            sub.handle(notify(sub, cseq=n, body=body), n+2)
        self.assertEqual(observations, [PROFILE+'scope=full active=port+udp ended=none',
                                        PROFILE+'scope=partial active=none ended=port'])
        self.assertFalse(sub.loss_event)
        self.assertEqual(sub.direction,'unknown')

    def test_unknown_diagnostics_do_not_appear_on_explicit_match(self):
        peer, sub, _ = begin()
        observations = []
        peer.registration_observer = observations.append
        sub.handle(notify(sub, body=mixed(CONTACT)), 2)
        self.assertEqual(sub.direction, 'active')
        loss = doc(reg(contact(state='terminated', event='deactivated')), 1, 'partial')
        sub.handle(notify(sub, body=loss, cseq=2), 3)
        self.assertEqual(sub.loss_event, 'deactivated')
        self.assertEqual(observations, [])

    def test_no_diagnostic_for_refusal_or_withdrawal(self):
        seen = []
        with redirect_stdout(StringIO()):
            for message in (reply(own=PORT), reply(life=0), reply(own='<'+UDP+'>')):
                with self.assertRaises(ValueError):
                    ims.binding_lifetime(message, LOCAL, 7200, observe=seen.append)
            self.assertEqual(ims.binding_lifetime(reply(own=PORT), LOCAL, 0, observe=seen.append), 0)
        self.assertEqual(seen, [])

    def test_observer_failure_has_no_authority(self):
        def fail(line):
            raise OSError()
        self.assertEqual(evaluate(reply(PORT), fail)[0], 600)
        peer, sub, _ = begin()
        peer.registration_observer = fail
        sub.handle(notify(sub, body=mixed()), 2)
        self.assertEqual(sub.direction,'unknown')
        self.assertTrue(peer.answers[-1].startswith('SIP/2.0 200 '))
        self.assertIsNone(sub.loss_event)


if __name__ == '__main__':
    unittest.main()
