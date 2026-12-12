"""Offline-only checks. Every file and reported label below is synthetic."""
import contextlib
import copy
import io
import json
import os
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
READER = runpy.run_path(str(HERE / 'a22x-sim'))['sample'].__globals__
BOOT = str(READER['uuid'].UUID(int=1))
OTHER = str(READER['uuid'].UUID(int=2))
WHEN = '2000-01-01T00:00:00.000+00:00'
PRESENCE = 'sim-card-presence'
STATUS = 'sim-card-status'
UICC = 'sim-uicc-file'
ATR = 'sim-atr'
RUNTIME = 'service-continuity'
LABELS = {
    PRESENCE: ('SIM1 card_type=REPORTED identifier=READ\n'
               'SIM2 card_type=NO_REPORT identifier=NO_REPORT\n'),
    STATUS: ('SIM1 READY events=3 latest=PB_INIT_COMPLETE query=NOT_SENT\n'
             'SIM2 CARD_NOT_PRESENT events=1 latest=CARD_NOT_PRESENT query=NOT_SENT\n'),
    UICC: ('SIM1 state=NOT_SENT apps_sent=0 apps_reply=0 file_sent=0 file_reply=0 '
           'sw1=0 sw2=0 terminal=0 tx_attempted=0\n'),
    ATR: 'SIM1 state=NOT_SENT bytes=0 convention=NONE source=NONE\n',
    RUNTIME: 'enabled=1 attempted=1 finished=0 result=0\n' + 'x'*800 + '\n',
}
PROOF_KEYS = {'last_verified_identifier_read', 'uicc_file_history',
              'atr_history', 'physical_card_confirmation'}
MARKER = 'UNEXPECTED_FIELD'
READ = ('SIM1 state=FILE_READ apps_sent=0 apps_reply=0 file_sent=1 file_reply=1 '
        'sw1=144 sw2=0 terminal=0 tx_attempted=1\n')
VALID = 'SIM1 state=VALID bytes=12 convention=DIRECT source=LIVE\n'


def encoded(data):
    return json.dumps(data, separators=(',', ':')).encode('ascii')


class Fixture(unittest.TestCase):
    def setUp(self):
        path = self.enterContext(tempfile.TemporaryDirectory(dir=HERE))
        self.root = Path(path)
        self.driver = self.root / 'debug'
        self.driver.mkdir()
        self.current = self.root / 'current.json'
        self.parsed = {}
        self.live = READER['LiveFile'](self.current)
        self.now = 0
        self.enterContext(patch.dict(READER, uptime=lambda: self.now, utc=lambda: WHEN,
                                     boot=lambda: BOOT))
        for name, value in LABELS.items():
            self.put(name, value)

    def put(self, name, value):
        (self.driver / name).write_bytes(value if type(value) is bytes else value.encode())

    def observe(self):
        return READER['sample'](self.driver, BOOT, self.parsed)

    def publish(self, at=None):
        self.now = self.now + 100_000_000 if at is None else at
        return self.live.update(self.observe())

    def api(self):
        return READER['public'](self.driver, self.current)

    def fallback(self, boot=BOOT):
        loader = READER['load_current']
        with patch.dict(READER, sample=lambda *_: {'state': 'UNAVAILABLE'}, boot=lambda: boot,
                        load_current=lambda p, b: loader(p, b, owner=os.geteuid())):
            return self.api()

    def assert_no_proof(self, info):
        self.assertEqual(set(info), {'live', 'source'} | PROOF_KEYS)
        for key in PROOF_KEYS:
            self.assertIsNone(info[key])
        self.assertFalse({'boot_id', 'instance', 'schema'} & set(info['live']))
        text = io.StringIO()
        with contextlib.redirect_stdout(text):
            READER['render'](info)
        for secret in (BOOT, MARKER):
            self.assertNotIn(secret, encoded(info).decode())
            self.assertNotIn(secret, text.getvalue())


class Slots(Fixture):
    def test_both_slots(self):
        info = self.api()
        self.assertEqual(info['source'], 'debugfs')
        live = info['live']
        self.assertEqual(live['status']['card_status'], 'READY')
        self.assertEqual(live['presence']['identifier'], 'READ')
        self.assertEqual(live['sim2']['status']['card_status'], 'CARD_NOT_PRESENT')
        self.assertEqual(live['sim2']['presence']['identifier'], 'NO_REPORT')
        self.assertEqual(set(live['sim2']), {'presence', 'status'})
        self.assert_no_proof(info)

    def test_no_report_does_not_infer_absence(self):
        self.put(STATUS, LABELS[STATUS].splitlines(True)[0] + 'SIM2 NO_REPORT events=0 latest=NO_REPORT\n')
        report = self.observe()['sim2']['status']
        self.assertEqual(report, dict(card_status='NO_REPORT', events=0, latest='NO_REPORT', query=None))

    def test_status_changes_each_slot(self):
        self.assertTrue(self.publish())
        for i in (0, 1):
            rows = LABELS[STATUS].splitlines(True)
            for status in ('CARD_NOT_PRESENT', 'PIN_REQUIRED', 'PUK_REQUIRED', 'CARD_BLOCKED',
                           'LOCK_SC', 'CARD_ERROR', 'READY'):
                rows[i] = f'SIM{i+1} {status} events=4 latest={status} query=NOT_SENT\n'
                self.put(STATUS, ''.join(rows))
                self.assertTrue(self.publish())
                data = self.observe()
                self.assertEqual((data if i == 0 else data['sim2'])['status']['card_status'], status)
            self.put(STATUS, LABELS[STATUS])

    def test_only_sim2_changes_before_heartbeat(self):
        self.assertTrue(self.publish(0))
        for i, pair in enumerate((('REPORTED', 'READ'), ('NO_REPORT', 'NO_REPORT')), 1):
            row = f'SIM2 card_type={pair[0]} identifier={pair[1]}\n'
            self.put(PRESENCE, LABELS[PRESENCE].splitlines(True)[0] + row)
            self.assertTrue(self.publish(i))
            self.assertEqual(self.fallback()['live']['sim2']['presence']['identifier'], pair[1])
        self.put(STATUS, LABELS[STATUS].replace('events=1', 'events=2'))
        self.assertTrue(self.publish(3))
        self.assertEqual(self.fallback()['live']['sim2']['status']['events'], 2)

    def test_each_endpoint_is_reread(self):
        with patch.dict(READER, read_label=unittest.mock.Mock(wraps=READER['read_label'])):
            for _ in range(10):
                self.publish()
            calls = READER['read_label'].call_args_list
        self.assertEqual([call.args[1] for call in calls], list(LABELS) * 10)
        self.assertEqual(len(self.parsed), 5)

    def test_invalid_slot_order_and_data(self):
        for name, key in ((STATUS, 'status'), (PRESENCE, 'presence')):
            valid = LABELS[name]
            rows = valid.splitlines(True)
            for broken in (rows[0], rows[1] + rows[0], rows[0] * 2,
                           valid.replace('SIM2', 'SIM3'), valid + rows[1], valid.rstrip(),
                           valid + MARKER, b'\xff'):
                self.put(name, broken)
                live = self.observe()
                self.assertEqual(live[key], {'invalid': True})
                self.assertEqual(live['sim2'][key], {'invalid': True})
            self.put(name, valid)
            self.assertNotIn('invalid', self.observe()[key])

    def test_status_counter_bounds_and_consistency(self):
        for bad in ('events=0', 'events=01', f'events={1 << 32}', 'events=-1', 'events=x'):
            self.put(STATUS, LABELS[STATUS].replace('events=1', bad))
            self.assertEqual(self.observe()['status'], {'invalid': True})
        for bad in ('latest=READY', 'latest=NO_REPORT', 'latest=UNKNOWN'):
            self.put(STATUS, LABELS[STATUS].replace('latest=CARD_NOT_PRESENT', bad))
            self.assertEqual(self.observe()['status'], {'invalid': True})
        self.put(STATUS, LABELS[STATUS].replace('events=1', f'events={(1 << 32)-1}'))
        self.assertEqual(self.observe()['sim2']['status']['events'], (1 << 32) - 1)

    def test_missing_and_corrupt_are_current(self):
        self.assertTrue(self.publish())
        (self.driver / STATUS).unlink()
        self.assertTrue(self.publish())
        self.assertIsNone(self.fallback()['live']['status'])
        self.put(STATUS, 'broken\n')
        self.assertTrue(self.publish())
        self.assertEqual(self.fallback()['live']['status'], {'invalid': True})
        self.put(STATUS, LABELS[STATUS])
        self.assertTrue(self.publish())
        self.assertEqual(self.fallback()['live']['status']['card_status'], 'READY')

    def test_absence_then_return(self):
        for k in (STATUS, PRESENCE):
            (self.driver / k).unlink()
        self.assertEqual(self.observe()['state'], 'NO_ENDPOINTS')
        self.driver.rename(self.root / 'elsewhere')
        self.assertEqual(self.observe()['state'], 'NO_LIVE_MODEM')
        (self.root / 'elsewhere').rename(self.driver)
        self.put(STATUS, LABELS[STATUS])
        self.assertEqual(self.observe()['state'], 'LIVE')
        self.assertIsNone(self.observe()['presence'])

    def test_invalid_runtime(self):
        for malformed in ('enabled=1 attempted=1 finished=0\n',
                          'enabled=1 attempted=1 finished=0 result=0',
                          'enabled=1 attempted=1 finished=0 result=0 result=0\n',
                          'enabled=1 attempted=1 finished=0 result=0 ' + 'X'*512 + '\n'):
            self.put(RUNTIME, malformed)
            self.assertEqual(self.observe()['state'], 'LIFECYCLE_UNKNOWN')
            self.assert_no_proof(self.api())

    def test_ending_then_restart(self):
        self.publish()
        self.put(RUNTIME, LABELS[RUNTIME].replace('finished=0', 'finished=1'))
        self.assertTrue(self.publish())
        self.assertEqual(self.fallback()['live']['state'], 'RUNTIME_ENDED')
        self.assert_no_proof(self.api())
        self.put(RUNTIME, LABELS[RUNTIME].replace('attempted=1', 'attempted=0'))
        self.assertTrue(self.publish())
        self.assertEqual(self.observe()['state'], 'LIVE')

    def test_ancillary_reports_never_certify_physical_read(self):
        for sent in (0, 1):
            self.put(UICC, READ.replace('apps_sent=0 apps_reply=0', f'apps_sent={sent} apps_reply={sent}'))
            self.put(ATR, VALID.replace('LIVE', 'TERMINAL' if sent else 'LIVE'))
            self.publish()
            for report in (self.api(), self.fallback()):
                self.assertEqual(report['live']['uicc']['result'], 'FILE_READ')
                self.assertEqual(report['live']['atr']['valid'], True)
                self.assert_no_proof(report)
        self.put(UICC, LABELS[UICC])
        self.put(ATR, LABELS[ATR])
        self.publish()
        self.assertEqual(self.fallback()['live']['uicc']['result'], 'NOT_SENT')
        self.assertFalse(self.fallback()['live']['atr']['valid'])

    def test_invalid_ancillary_reports(self):
        for key, bad in (('sw1=144', 'sw1=0'), ('sw2=0', 'sw2=1'), ('sw1=144', 'sw1=256'),
                         ('file_reply=1', 'file_reply=0'), ('tx_attempted=1', 'tx_attempted=0'),
                         ('SIM1', 'SIM2')):
            self.put(UICC, READ.replace(key, bad))
            self.assertEqual(self.observe()['uicc'], {'invalid': True})
        for key, bad in (('bytes=12', 'bytes=1'), ('bytes=12', 'bytes=34'),
                         ('SIM1', 'SIM2'), ('DIRECT', 'NONE'), ('source=LIVE', 'source=NONE')):
            self.put(ATR, VALID.replace(key, bad))
            self.assertEqual(self.observe()['atr'], {'invalid': True})


class TimingAndErrors(Fixture):
    def test_exact_heartbeat_and_suspend(self):
        for tick, changed in ((0, True), (899_999_999, False), (900_000_000, True),
                              (94_000_000_000, True), (0, True)):
            self.assertEqual(self.publish(tick), changed)

    def test_bounded_writes(self):
        self.assertEqual(sum(self.publish() for _ in range(900)), 100)

    def test_replacement_generation_and_missing_output(self):
        self.assertTrue(self.publish())
        (self.driver / PRESENCE).rename(self.root / 'old')
        self.put(PRESENCE, LABELS[PRESENCE])
        self.assertTrue(self.publish())
        self.current.unlink()
        self.assertTrue(self.publish())
        self.current.write_text('{}')
        self.assertTrue(self.publish())

    def test_real_collect_loop_cadence_without_a_modem(self):
        delays, writes, reads = [], [], []
        real_sample = READER['sample']
        class Stop(Exception):
            pass
        def fake_sleep(delay):
            delays.append(delay)
            self.now += round(delay * 1e9)
            if len(delays) == 1:
                self.driver.rename(self.root / 'absent')
            elif len(delays) == 2:
                (self.root / 'absent').rename(self.driver)
                self.put(RUNTIME, 'broken\n')
            elif len(delays) == 3:
                self.put(RUNTIME, LABELS[RUNTIME].replace('finished=0', 'finished=1'))
            elif len(delays) == 4:
                for name in (PRESENCE, STATUS):
                    (self.driver / name).unlink()
            else:
                raise Stop()
        def sample(path, boot, parsed):
            self.assertEqual(path, self.driver)
            data = real_sample(path, boot, parsed)
            reads.append(data['state'])
            return data
        def emit(path, record):
            self.assertEqual(path, self.current)
            writes.append(record['state'])
        with patch.dict(READER, CURRENT=self.current, DRIVER=self.driver, sample=sample, atomic=emit), \
                patch.object(os, 'geteuid', return_value=0), \
                patch.object(os.path, 'ismount', return_value=True), \
                patch.object(READER['time'], 'sleep', side_effect=fake_sleep):
            with self.assertRaises(Stop):
                READER['collect']()
        self.assertEqual(delays, [.1, .25, .1, .1, .1])
        self.assertEqual(reads, ['LIVE', 'NO_LIVE_MODEM', 'LIFECYCLE_UNKNOWN', 'RUNTIME_ENDED', 'NO_ENDPOINTS'])
        self.assertEqual(reads, writes)
        self.assertEqual(set(self.root.iterdir()), {self.driver})

    def test_collector_without_service_privileges(self):
        with patch.object(os, 'geteuid', return_value=42), self.assertRaises(SystemExit):
            READER['collect']()

    def test_atomic_failure_is_not_acknowledged(self):
        self.publish(0)
        old = self.current.read_bytes()
        self.put(STATUS, LABELS[STATUS].replace('READY', 'CARD_ERROR'))
        with patch.object(os, 'replace', side_effect=OSError), self.assertRaises(OSError):
            self.publish(100)
        self.assertEqual(self.current.read_bytes(), old)
        self.assertEqual(set(self.root.iterdir()), {self.driver, self.current})
        self.assertTrue(self.publish(101))

    def test_short_reads(self):
        sample = self.observe()
        original = os.read
        for size in (1, 2, 7, 17, 43, 91, 130):
            with patch.object(os, 'read', side_effect=lambda f, n: original(f, min(size, n))):
                self.assertEqual(self.observe(), sample)

    def test_blocked_open_and_stat(self):
        original = os.open
        for role in (PRESENCE, STATUS, ATR, UICC):
            def limited(name, *args, **kwargs):
                if name == role:
                    raise PermissionError
                return original(name, *args, **kwargs)
            with patch.object(os, 'open', side_effect=limited):
                data = self.observe()
            if role in (PRESENCE, STATUS):
                self.assertEqual(data['state'], 'UNAVAILABLE')
            else:
                self.assertEqual(data['atr' if role == ATR else 'uicc'], {'unreadable': True})
        with patch.object(os, 'stat', side_effect=PermissionError):
            self.assertEqual(self.observe()['state'], 'UNAVAILABLE')
        with patch.object(os, 'open', side_effect=PermissionError):
            self.assertEqual(self.observe()['state'], 'UNAVAILABLE')

    def test_endpoint_links_and_oversized_input(self):
        for name, field in ((PRESENCE, 'presence'), (STATUS, 'status'), (ATR, 'atr'), (UICC, 'uicc')):
            self.put(name, LABELS[name] + ' '*520)
            self.assertEqual(self.observe()[field], {'invalid': True})
            path = self.driver / name
            path.unlink()
            path.symlink_to(self.driver / RUNTIME)
            self.assertEqual(self.observe()[field], {'invalid': True})
            path.unlink()
            self.put(name, LABELS[name])
        link = self.root / 'link'
        link.symlink_to(self.driver)
        self.assertEqual(READER['sample'](link, BOOT)['state'], 'UNAVAILABLE')

    def test_file_descriptors_closed(self):
        before = len(list(Path('/proc/self/fd').iterdir()))
        for _ in range(100):
            self.publish()
            self.fallback()
        self.assertEqual(len(list(Path('/proc/self/fd').iterdir())), before)

    def test_no_saved_file_reuse(self):
        self.publish()
        original = self.current.read_bytes()
        self.driver.rename(self.root / 'absent')
        self.assertEqual(self.api()['live']['state'], 'NO_LIVE_MODEM')
        self.assertEqual(self.current.read_bytes(), original)


class Fallback(Fixture):
    def test_exact_freshness_and_boot(self):
        stamp = 5_000_000_000
        self.publish(stamp)
        for age in (-1, 0, 899_999_999, 2_500_000_000, 2_500_000_001, 94_000_000_000):
            self.now = stamp + age
            info = self.fallback()
            valid = 0 <= age <= 2_500_000_000
            self.assertEqual(info['source'], 'collector' if valid else 'UNAVAILABLE')
            self.assertEqual('presence' in info['live'], valid)
            self.assert_no_proof(info)
        self.now = stamp
        self.assertEqual(self.fallback(OTHER)['source'], 'UNAVAILABLE')

    def test_bad_boot_source_fails_closed(self):
        self.publish()
        with patch.dict(READER, boot=unittest.mock.Mock(side_effect=OSError)):
            result = self.api()
        self.assertEqual(result['source'], 'UNAVAILABLE')
        self.assert_no_proof(result)

    def test_direct_data_precedes_cache(self):
        self.publish()
        self.put(STATUS, LABELS[STATUS].replace('READY', 'PIN_REQUIRED'))
        self.assertEqual(self.api()['live']['status']['card_status'], 'PIN_REQUIRED')
        self.assertEqual(self.fallback()['live']['status']['card_status'], 'READY')
        self.put(STATUS, 'broken')
        self.assertEqual(self.api()['live']['status'], {'invalid': True})

    def test_reject_older_shape_and_bad_scalar_types(self):
        original = self.observe()
        old = original.copy()
        del old['schema']
        for data in (old, [], None, {}, original | {'state': MARKER}, original | {'extra': MARKER},
                     original | {'boottime_ns': False}, original | {'schema': 2.0},
                     original | {'instance': MARKER}, original | {'boot_id': OTHER},
                     original | {'utc': MARKER}, original | {'sim2': []},
                     original | {'state': 'UNAVAILABLE'}, original | {'state': []},
                     original | {'status': None}, original | {'atr': 1}, original | {'uicc': []}):
            self.current.write_bytes(encoded(data))
            info = self.fallback()
            self.assertEqual(info['source'], 'UNAVAILABLE')
            self.assert_no_proof(info)

    def test_oversize_malformed_duplicate(self):
        raw = encoded(self.observe())
        for data in (b'{', b'\xff', b'x' * 4097, b'[' * 1100 + b']' * 1100,
                     b'{"state":"LIVE",' + raw[1:],
                     raw.replace(b'"sim2":{', b'"sim2":{"presence":null,')):
            self.current.write_bytes(data)
            self.assertEqual(self.fallback()['source'], 'UNAVAILABLE')

    def test_nested_cache_cannot_inject_or_invent(self):
        self.put(UICC, READ)
        self.put(ATR, VALID)
        original = self.observe()
        for section, key, bad in (('presence', 'identifier', MARKER), ('sim2', 'extra', MARKER),
                                  ('status', 'events', True), ('status', 'query', MARKER),
                                  ('atr', 'valid', 1), ('atr', 'bytes', 0), ('atr', 'source', MARKER),
                                  ('uicc', 'file_reply', False), ('uicc', 'tx_attempted', False),
                                  ('uicc', 'sw1', 1), ('uicc', 'extra', MARKER)):
            data = copy.deepcopy(original)
            data[section][key] = bad
            self.current.write_bytes(encoded(data))
            info = self.fallback()
            self.assertEqual(info['source'], 'UNAVAILABLE')
            self.assert_no_proof(info)

    def test_untrusted_files(self):
        self.publish()
        self.assertIsNone(READER['load_current'](self.current, BOOT, owner=os.geteuid()+1))
        other = self.root / 'other'
        other.hardlink_to(self.current)
        self.assertEqual(self.fallback()['source'], 'UNAVAILABLE')
        self.current.unlink()
        self.current.symlink_to(other)
        self.assertEqual(self.fallback()['source'], 'UNAVAILABLE')

    def test_missing_current(self):
        self.assertEqual(self.fallback()['source'], 'UNAVAILABLE')

    def test_legacy_or_forged_records_are_ignored(self):
        for key in PROOF_KEYS:
            (self.root / key).write_bytes(encoded(dict(note=MARKER)))
        self.publish()
        self.assert_no_proof(self.api())
        self.assert_no_proof(self.fallback())
        self.current.write_bytes(encoded(self.observe() | {key: {'note':MARKER} for key in PROOF_KEYS}))
        self.assertEqual(self.fallback()['source'], 'UNAVAILABLE')
        self.assert_no_proof(self.fallback())

    def test_no_unrecognized_data_in_files_or_cli(self):
        self.put(RUNTIME, 'enabled=1 attempted=1 finished=0 result=0 note=' + MARKER + '\n')
        self.put(STATUS, LABELS[STATUS] + MARKER)
        self.publish()
        self.assertNotIn(MARKER.encode(), self.current.read_bytes())
        self.assert_no_proof(self.api())
        self.assert_no_proof(self.fallback())

    def test_cli_text_and_json(self):
        self.publish()
        expected = self.api()
        for flags in ([], ['--json']):
            with patch.dict(READER, public=lambda: expected), patch.object(sys, 'argv', ['a22x-sim'] + flags):
                buf = io.StringIO()
                with contextlib.redirect_stdout(buf):
                    READER['main']()
            text = buf.getvalue()
            if flags:
                self.assertEqual(json.loads(text), expected)
            else:
                self.assertIn('SIM1', text)
                self.assertIn('SIM2', text)
                self.assertNotIn(BOOT, text)


if __name__ == '__main__':
    unittest.main(verbosity=2)
