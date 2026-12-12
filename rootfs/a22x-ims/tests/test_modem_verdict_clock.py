"""Verify the A22x 8001 command-result window on a synthetic SIPC channel."""
from contextlib import ExitStack, redirect_stdout
from io import StringIO
import os
from pathlib import Path
import sys
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, os.environ.get('D13_VOLTE_DIR', str(Path(__file__).resolve().parent)))
import call_out as co


class Clock:
    CLOCK_BOOTTIME = time.CLOCK_BOOTTIME

    def __init__(self, shift=0, suspend=0):
        self.active_ms = self.boot_ms = 0
        self.wall_ms = 10000000
        self.shift_ms, self.suspend_ms = shift * 1000, suspend * 1000
        self.delays = []

    def time(self):
        return self.wall_ms / 1000

    def clock_gettime(self, kind):
        if kind != self.CLOCK_BOOTTIME:
            raise AssertionError('unexpected clock')
        return self.boot_ms / 1000

    def sleep(self, duration):
        self.delays.append(duration)
        amount = round(1000 * duration)
        self.active_ms += amount
        self.wall_ms += amount
        self.boot_ms += amount
        if len(self.delays) == 1:
            self.wall_ms += self.shift_ms
            self.boot_ms += self.suspend_ms
        if self.active_ms > 2000:
            raise AssertionError('poller exceeded elapsed deadline')


class ModemVerdictClock(unittest.TestCase):
    def run_command(self, cmd='1608', kind=3, reply_ms=None, value='0080', quick=False, **clock_args):
        clock = Clock(**clock_args)
        early_rows = (f'8 rx ipc0 8001/2 {cmd}030001\n'
                      f'9 rx ipc1 8001/2 {cmd}030001\n'
                      f'10 rx ipc0 8001/2 1699030001\n'
                      f'11 rx ipc0 8001/2 {cmd}020001\n')
        reads = []
        def replies(path):
            self.assertEqual(path, co.S + 'sec')
            reads.append(clock.boot_ms)
            row = f'12 rx ipc0 8001/2 {cmd}03{value}\n' if reply_ms is not None and clock.boot_ms >= reply_ms else ''
            return StringIO(early_rows + row)

        with ExitStack() as stack:
            stack.enter_context(patch.object(co, 'time', clock))
            stack.enter_context(patch.object(co, 'last_seq', return_value=8))
            write = stack.enter_context(patch.object(co, 'command'))
            stack.enter_context(patch.object(co, 'open', replies, create=True))
            output = stack.enter_context(redirect_stdout(StringIO()))
            result = co.modem(cmd, '01', kind, quick=quick)
        write.assert_called_once_with(f'raw {cmd}{kind:02x}01')
        return result, clock, reads, output.getvalue().strip()

    def test_forward_step_preserves_accepted_1608(self):
        result, clock, scans, message = self.run_command(reply_ms=40, shift=3600)
        self.assertIs(result, True)
        self.assertEqual(scans, [0, 20, 40])
        self.assertEqual(clock.delays, [.02, .02])
        self.assertEqual(message, 'modem accepted 1608')

    def test_rollback_cannot_accept_late_result(self):
        result, clock, scans, message = self.run_command(reply_ms=1520, shift=-3600)
        self.assertIs(result, False)
        self.assertEqual(clock.boot_ms, 1500)
        self.assertEqual(scans[-1], 1480)
        self.assertEqual(message, 'no verdict for 1608')

    def test_expired_result_after_suspend(self):
        result, clock, scans, message = self.run_command(reply_ms=1600, suspend=2)
        self.assertIs(result, False)
        self.assertEqual(clock.active_ms, 20)
        self.assertEqual(scans, [0])
        self.assertEqual(message, 'no verdict for 1608')

    def test_steady_clock_accept_and_refusal(self):
        for value, expected, message in [('0080', True, 'accepted'), ('0001', False, 'refused')]:
            with self.subTest(value=value):
                result, clock, scans, output = self.run_command(cmd='1612', reply_ms=40, value=value)
                self.assertIs(result, expected)
                self.assertEqual(clock.delays, [.02, .02])
                self.assertEqual(scans, [0, 20, 40])
                self.assertEqual(output, f'modem {message} 1612')

    def test_fast_incoming_first_two_phases_then_normal(self):
        for cmd in ('1606', '1612'):
            for value, expected in [('0080', True), ('0001', False)]:
                with self.subTest(cmd=cmd, value=value):
                    result, clock, scans, output = self.run_command(
                        cmd, reply_ms=41, value=value, quick=True, shift=-3600)
                    self.assertIs(result, expected)
                    self.assertEqual(clock.delays, [.001]*16+[.004]*6+[.02])
                    self.assertEqual(scans, list(range(17))+list(range(20,41,4))+[60])
                    self.assertEqual(output, 'modem '+('accepted' if expected else 'refused')+' '+cmd)

    def test_fast_absolute_deadline_and_suspend(self):
        for pause, end in [(0,1500), (2,2001)]:
            result, clock, scans, output = self.run_command(
                '1606', quick=True, reply_ms=1500, suspend=pause, shift=3600)
            self.assertIs(result, False)
            self.assertEqual(clock.boot_ms, end)
            self.assertEqual(scans[-1], 0 if pause else 1480)
            self.assertEqual(output, 'no verdict for 1606')

    def test_prompt_reply(self):
        for delay in range(17):
            result, clock, scans, output = self.run_command('1612', quick=True, reply_ms=delay)
            self.assertIs(result, True)
            self.assertEqual(scans, list(range(delay+1)))

    def test_commands_without_8001_wait(self):
        for cmd, kind in [('1611', 5), ('0206', 3)]:
            with self.subTest(cmd=cmd, kind=kind):
                result, clock, scans, output = self.run_command(cmd, kind)
                self.assertIsNone(result)
                self.assertEqual(clock.delays, [.05])
                self.assertEqual(scans, [])
                self.assertEqual(output, '')


if __name__ == '__main__':
    unittest.main()
