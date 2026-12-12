"""Synthetic home-network decisions across a new registration and a changed card."""
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, mock_open, patch

import a22x_ims as service
import call_out
import dialplan
import ims
import volte_in


class HomeNetwork(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.providers = root / 'networks.xml'
        self.apns = root / 'apns.xml'
        self.providers.write_text('<serviceproviders><country code="zz"><provider><gsm>'
                                  '<network-id mcc="001" mnc="01"/>'
                                  '<network-id mcc="001" mnc="03"/>'
                                  '</gsm></provider></country></serviceproviders>')
        self.apns.write_text('<apns><apn mcc="001" mnc="002"/><apn mcc="001" mnc="039"/></apns>')
        self.enterContext(patch.object(dialplan, 'PROVIDERS', self.providers))
        self.enterContext(patch.object(dialplan, 'APNS_CONF', self.apns))
        dialplan.regions_by_plmn.cache_clear()
        self.addCleanup(dialplan.regions_by_plmn.cache_clear)
        self.alias = self.enterContext(patch.object(ims, 'open', mock_open(
            read_data='proxy 2001:db8::1 2001:db8::1 2001:db8::2')))
        self.ip = self.enterContext(patch.object(ims.subprocess, 'run', return_value=SimpleNamespace(
            stdout='inet6 2001:db8::3/64')))
        self.send = self.enterContext(patch.object(ims, 'command', side_effect=AssertionError))
        self.sock = self.enterContext(patch.object(ims.socket, 'socket', side_effect=AssertionError))

    def make(self, prefix):
        with patch.object(ims, 'imsi', return_value=prefix.ljust(15, '7')):
            return ims.Ims()

    def tearDown(self):
        self.send.assert_not_called()
        self.sock.assert_not_called()

    def test_padding_and_distinct_home_after_swap(self):
        for home, code in [('00101', '001'), ('001002', '002')]:
            client = self.make(home)
            self.assertEqual(client.home_plmn, home)
            self.assertEqual(client.dom, 'ims.mnc%s.mcc001.3gppnetwork.org' % code)
            self.assertEqual(client.proxies, ['2001:db8::1', '2001:db8::2'])

    def test_no_guess_from_the_visited_network(self):
        for prefix in ('001039', '001998', ''):
            with self.assertRaisesRegex(RuntimeError, 'unknown or ambiguous'):
                self.make(prefix)

    def test_no_default_proxy(self):
        for alias in ('proxy', 'proxy ::'):
            with patch.object(ims, 'open', mock_open(read_data=alias)):
                with self.assertRaisesRegex(RuntimeError, 'no proxy advertised'):
                    self.make('00101')
        self.ip.assert_not_called()

    def test_country_from_current_card_only(self):
        with patch.object(dialplan, 'normalize_national', return_value=None) as normalize:
            for prefix in ('00101', '001002', '001998'):
                self.assertIsNone(dialplan.full_number('0' * 8, prefix.ljust(15, '7')))
            normalize.assert_called_once_with('0' * 8, 'ZZ')

    def test_ussi_is_bound_to_registration(self):
        ctx = SimpleNamespace(ims=self.make('00101'))
        manager = service.UssiDialogs(ctx)
        with patch.dict(call_out.M, ussi_by_plmn={'00101': 'online'}), patch.object(service, 'say') as say:
            manager.registered()
            self.assertTrue(manager.cookie)
            say.assert_called_once_with('ussi', 'ready', manager.cookie, 'online')
            ctx.ims = self.make('001002')
            manager.registered()
            self.assertIsNone(manager.cookie)
            self.assertEqual(say.call_count, 1)

    def test_media_changes_and_unknown_stays_unassigned(self):
        with patch.dict(call_out.M, mno_by_plmn={'00101': 5, '001002': 513}):
            for home, suffix in [('00101', '0500'), ('001002', '0102'), ('00190', '0000')]:
                self.assertTrue(all(v.endswith(suffix) for v in call_out.channel_profile(home)))

    def test_single_owner_entry_point(self):
        self.assertTrue(callable(service.main))
        for module in (call_out, volte_in):
            self.assertFalse(hasattr(module, 'main'))
        self.assertFalse(hasattr(volte_in, 'reply'))

    def test_shared_queue_only_answers_primary_client(self):
        with (patch.object(ims, 'last_seq', return_value=2),
              patch.object(ims, 'open', mock_open(read_data='2 1 ipc0 0101/2 aa\n3 1 ipc1 0101/2 bb\n4 1 ipc0 0101/2 cc\n')),
              patch.object(ims, 'command') as stub):
            self.assertEqual(ims.request('010102', '0101'), bytes([0xcc]))
            stub.assert_called_once()


if __name__ == '__main__':
    unittest.main()
