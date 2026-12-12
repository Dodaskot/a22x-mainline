"""Drive the stock D13 service with different network and elapsed clocks."""
import unittest
from unittest.mock import patch
import test_cs_return as radio
import a22x_ims as service


class Timebase(unittest.TestCase):
    setUp = radio.RadioClock.setUp

    def skew(self, delta):
        self.enterContext(patch.object(service.time, 'time', lambda: self.now + delta))
        self.network.refresh.return_value = self.network.register.return_value

    def test_idle_rollback_does_not_skip_renewal(self):
        self.skew(-86400)
        self.now += 52
        self.s.upkeep()
        self.network.refresh.assert_called_once()
        self.assertAlmostEqual(self.s.refresh_at, self.now + 50)

    def test_idle_forward_does_not_trigger_early_renewal(self):
        self.skew(86400)
        self.now += 12
        self.s.upkeep()
        self.network.refresh.assert_not_called()

    def test_in_call_renewal_after_wall_clock_rollback(self):
        self.skew(-7200)
        self.now += 55
        self.s.check_session()
        self.network.refresh.assert_called_once()

    def test_retry_is_not_bypassed_by_wall_clock_change(self):
        self.s.lost('refresh-failed')
        self.network.register.reset_mock()
        self.skew(86400)
        self.now += service.CHECK
        self.s.upkeep()
        self.network.register.assert_not_called()

    def test_no_full_day_wait_after_wall_clock_rollback(self):
        self.s.lost('refresh-failed')
        self.network.register.reset_mock()
        self.skew(-86400)
        self.now += service.RETRY[0] + service.CHECK
        self.s.upkeep()
        self.network.register.assert_called_once()

    def test_suspend_reached_expiry_even_when_civil_clock_did_not_advance(self):
        self.skew(-101)
        self.now += 101
        self.s.upkeep()
        self.assertFalse(self.s.registered)
        self.network.refresh.assert_not_called()


if __name__ == '__main__':
    unittest.main()
