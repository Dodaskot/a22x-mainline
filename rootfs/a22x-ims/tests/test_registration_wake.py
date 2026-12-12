"""Synthetic D13 time and local pipe tests. No live modem, RTC, or power daemon."""
import os
import select
import socket
import sys
import time
import unittest
from contextlib import ExitStack
from unittest.mock import Mock, patch

import a22x_ims as A
import test_cs_return as radio
from test_refresh_mt import Fixture


class Scheduled(unittest.TestCase):
    def setUp(self):
        radio.RadioClock.setUp(self)
        self.network.refresh.return_value = self.network.register.return_value
        self.rd, self.wr = os.pipe2(os.O_NONBLOCK|os.O_CLOEXEC)
        self.addCleanup(os.close,self.wr)
        self.create = self.enterContext(patch.object(os,'timerfd_create',return_value=self.rd,create=True))
        self.settimer = self.enterContext(patch.object(os,'timerfd_settime_ns',create=True))
        self.alarm = self.s.renewal_wake = A.RegistrationWake()
        self.addCleanup(self.alarm.close)
        self.enterContext(patch.object(self.alarm,'power_request',side_effect=AssertionError))

    def expire(self):
        os.write(self.wr,(1).to_bytes(8,sys.byteorder))

    def test_once_on_granted_deadline(self):
        for _ in range(3):
            self.s.step(0)
        self.create.assert_called_once_with(9,flags=os.O_CLOEXEC|os.O_NONBLOCK)
        self.settimer.assert_called_once_with(self.rd,flags=1,initial=150_000_000_000)
        self.assertEqual(self.alarm.due,self.s.refresh_at)

    def test_wake_at_half_lease(self):
        self.s.step(0)
        self.now += 50
        self.expire()
        # A due timer and an ordinary loop turn must not cause two renewals.
        self.s.step(0)
        self.s.step(0)
        self.network.refresh.assert_called_once()
        self.assertEqual(self.alarm.due,200)

    def test_single_refresh_after_simulated_suspend(self):
        self.s.step(0)
        real_select=select.select
        def wake(fds, *args):
            if self.rd in fds:
                self.assertIn(self.sock, fds)
                self.assertIn(self.s.cmds.fd, fds)
                self.now+=50
                self.expire()
                return [self.rd],[],[]
            return real_select(fds,*args)
        with patch.object(select,'select',side_effect=wake):
            self.s.step()
        self.network.refresh.assert_called_once()
        self.assertEqual(self.alarm.due,200)
        self.s.step(0)
        self.s.step(0)
        self.network.refresh.assert_called_once()
        self.assertEqual(self.alarm.due,200)

    def test_ready_request_and_timer_together(self):
        self.s.step(0)
        self.s.idle_request=Mock()
        self.expire()
        self.peer.send(b'OPTIONS fixture')
        self.s.step(0)
        self.s.idle_request.assert_called_once()
        self.network.refresh.assert_not_called()
        self.assertIsNone(self.alarm.due)

    def test_deadline_crossed_before_select(self):
        self.s.step(0)
        self.now=149.999
        upkeep=self.s.upkeep
        def cross():
            upkeep()
            if self.now<150:
                self.now=150.001
                self.expire()
        with patch.object(self.s,'upkeep',side_effect=cross):
            self.s.step(0)
        self.network.refresh.assert_called_once()
        self.assertAlmostEqual(self.alarm.due,200.001)
        self.assertEqual(self.settimer.call_count,2)

    def test_no_renewal_while_on_edge(self):
        self.s.step(0)
        self.lte=False
        self.now+=52
        self.expire()
        with patch.object(self.alarm,'power_request',return_value=True) as send:
            self.s.step(0)
            self.assertIsNone(self.alarm.due)
            name=self.alarm.lease
            self.assertIsNotNone(name)
            with patch.object(select,'select',return_value=([],[],[])) as poll:
                self.s.step()
                self.assertGreater(poll.call_args.args[3],0)
                self.assertLessEqual(poll.call_args.args[3],1)
            self.network.refresh.assert_not_called()
            send.assert_called_once_with('block '+name+' 45 IMS')
            self.lte=True
            self.now+=2
            self.s.step(0)
            self.network.refresh.assert_called_once()
            self.assertEqual(self.alarm.due,204)
            send.assert_called_with('unblock '+name)

    def test_timer_wakes_into_transient_radio_gap(self):
        self.s.step(0)
        real_select=select.select
        def wake(fds,*args):
            if self.rd not in fds:
                return real_select(fds,*args)
            self.lte=False
            self.now=150
            self.expire()
            return [self.rd],[],[]
        with patch.object(self.alarm,'power_request',return_value=True) as send:
            with patch.object(select,'select',side_effect=wake):
                self.s.step()
            self.assertEqual(send.call_count,1)
            name=self.alarm.lease
            self.now=195
            self.s.step(0)
            self.network.refresh.assert_not_called()
            self.assertFalse(self.s.registered)
            send.assert_called_with('unblock '+name)
            self.assertIsNone(self.alarm.due)

    def test_broker_down_during_radio_wait_is_bounded(self):
        self.s.step(0)
        self.lte=False
        self.now=150
        self.expire()
        with patch.object(self.alarm,'power_request',return_value=False) as send:
            for _ in range(5):
                self.s.step(0)
                self.now+=1
            send.assert_called_once()
            self.assertIsNone(self.alarm.due)
            self.network.refresh.assert_not_called()
            self.pdn=('new','new')
            self.s.step(0)
            self.assertFalse(self.s.registered)

    def test_ordinary_edge_does_not_inhibit_suspend(self):
        self.s.step(0)
        self.lte=False
        self.now+=15
        self.s.step(0)
        self.assertEqual(self.alarm.due,150)
        self.assertIsNone(self.alarm.lease)

    def test_expired_after_extended_sleep(self):
        self.s.step(0)
        self.now+=105
        self.s.step(0)
        self.network.refresh.assert_not_called()
        self.assertIsNone(self.alarm.due)

    def test_alarm_error_does_not_cancel_renewal(self):
        self.settimer.side_effect=PermissionError()
        self.s.step(0)
        self.assertIsNone(self.alarm.fd)
        self.now+=52
        self.s.step(0)
        self.network.refresh.assert_called_once()
        self.assertTrue(self.s.registered)

    def test_disarm_on_loss(self):
        self.s.step(0)
        self.s.lost('test')
        self.settimer.assert_called_with(self.rd,flags=1,initial=0)

    def test_initial_grant_is_armed_before_wait(self):
        self.s.set_lifetime(self.network.register.return_value)
        self.assertEqual(self.alarm.due,self.s.refresh_at)

    def test_quit(self):
        self.s.step(0)
        self.s.cmds.queue.append(('quit',''))
        self.s.run()
        self.assertIsNone(self.alarm.fd)
        self.network.deregister.assert_called_once()

    def test_create_denied_no_second_backend(self):
        self.create.side_effect=PermissionError()
        with patch.object(A.RegistrationWake,'_older_python') as alt:
            alarm=A.RegistrationWake()
            self.assertIsNone(alarm.fd)
            alt.assert_not_called()


class Lease(unittest.TestCase):
    def setUp(self):
        self.alarm=object.__new__(A.RegistrationWake)
        self.alarm.lease=self.alarm.due=self.alarm.fd=None

    def test_scoped_name_timeout_and_release(self):
        with patch.object(self.alarm,'power_request',return_value=True) as send:
            self.alarm.hold()
            self.alarm.hold()
            name=self.alarm.lease
            self.assertRegex(name,r'^a22x-ims-[0-9a-f]{16}$')
            send.assert_called_once_with('block '+name+' 45 IMS')
            self.alarm.close()
            self.alarm.release()
            send.assert_called_with('unblock '+name)
            self.assertEqual(send.call_count,2)

    def test_unavailable_broker(self):
        with patch.object(socket,'socket',side_effect=FileNotFoundError()), patch.object(A,'log'):
            self.alarm.hold()
            self.assertIsNone(self.alarm.lease)

    def test_extend_radio_lease_once_on_actual_refresh(self):
        with patch.object(self.alarm,'power_request',return_value=True) as send:
            self.alarm.hold(for_radio=True)
            name=self.alarm.lease
            self.alarm.hold(for_radio=True)
            self.alarm.hold()
            self.alarm.hold()
            self.alarm.release()
            self.assertEqual([x.args[0] for x in send.call_args_list],
                             ['block '+name+' 45 IMS']*2+['unblock '+name])

    def test_incoming_during_refresh_after_late_lte(self):
        with ExitStack() as stack:
            f=Fixture(stack,'old-answer')
            f.service.renewal_wake=self.alarm
            with patch.object(self.alarm,'power_request',return_value=True) as send:
                with patch.object(A,'on_lte',return_value=False):
                    f.service.upkeep()
                    name=self.alarm.lease
                    f.clock.now+=42
                    f.service.upkeep()
                    self.assertFalse(f.renewals)
                f.run()
                self.assertEqual(len(f.renewals),1)
                self.assertTrue(any(event[0]=='active' for event in f.events))
                self.assertEqual([x.args[0] for x in send.call_args_list],
                                 ['block '+name+' 45 IMS']*2+['unblock '+name])

    def test_split_answer(self):
        with patch.object(socket,'socket') as factory:
            ctrl=factory.return_value.__enter__.return_value
            ctrl.recv.side_effect=[b'o',b'k',b'\n']
            self.assertTrue(self.alarm.power_request('fixture'))

    def test_lost_ack_retains_only_own_release_name(self):
        with patch.object(socket,'socket') as factory, patch.object(A,'log'):
            ctrl=factory.return_value.__enter__.return_value
            ctrl.recv.side_effect=[TimeoutError(),b'ok\n']
            self.alarm.hold()
            name=self.alarm.lease
            self.assertIsNotNone(name)
            self.alarm.release()
            ctrl.sendall.assert_called_with(('unblock '+name+'\n').encode())

    def test_set_new_alarm_before_releasing_lease(self):
        with ExitStack() as stack:
            f=Fixture(stack,'old-answer')
            f.service.renewal_wake=self.alarm
            ordered=[]
            def planned(deadline):
                if deadline and f.renewals:
                    ordered.append('armed')
            def sent(cmd):
                ordered.append(cmd.split()[0])
                return True
            with patch.object(self.alarm,'plan',side_effect=planned), \
                    patch.object(self.alarm,'power_request',side_effect=sent):
                f.run()
            self.assertEqual(ordered[:3],['block','armed','unblock'])

    def test_renewal_with_incoming_and_unavailable_broker(self):
        with ExitStack() as stack:
            f=Fixture(stack,'old-answer')
            f.service.renewal_wake=self.alarm
            with patch.object(self.alarm,'power_request',return_value=False) as send:
                f.run()
                send.assert_called_once()
                self.assertTrue(f.service.registered)
                self.assertEqual(len(f.renewals),1)
                self.assertTrue(any(event[0]=='active' for event in f.events))

    def test_releases_during_success_and_failure(self):
        for scenario in ['old-answer','rekey-refused']:
            with self.subTest(scenario=scenario), ExitStack() as stack:
                f=Fixture(stack,scenario)
                f.service.renewal_wake=self.alarm
                with patch.object(self.alarm,'power_request',return_value=True) as send:
                    f.run()
                    self.assertIsNone(self.alarm.lease)
                    self.assertEqual(send.call_count,2)
                    self.assertEqual(send.call_args.args[0].split()[0],'unblock')

    def test_unstarted_exchange(self):
        with ExitStack() as stack:
            f=Fixture(stack,'old-answer')
            f.service.renewal_wake=self.alarm
            with patch.object(f.service.ims,'start_refresh',return_value=None), \
                    patch.object(self.alarm,'power_request') as send:
                f.service._refresh_due()
                send.assert_not_called()

    def test_local_socket_only(self):
        fd, peer=socket.socketpair()
        self.addCleanup(peer.close)
        self.addCleanup(fd.close)
        ctrl=Mock()
        ctrl.__enter__=Mock(return_value=ctrl)
        ctrl.__exit__=Mock(return_value=False)
        ctrl.sendall=fd.sendall
        ctrl.recv=fd.recv
        peer.sendall(b'ok\n')
        with patch.object(socket,'socket',return_value=ctrl) as factory:
            self.alarm.hold()
            ctrl.connect.assert_called_once_with('/run/t2-powerd.sock')
            factory.assert_called_once_with(socket.AF_UNIX,socket.SOCK_STREAM)
            self.assertEqual(peer.recv(80), ('block '+self.alarm.lease+' 45 IMS\n').encode())


class HostClock(unittest.TestCase):
    def test_real_nonwaking_timerfd(self):
        # The host smoke test uses ordinary CLOCK_BOOTTIME, never a wake alarm.
        with patch.object(A.RegistrationWake,'CLOCK',time.CLOCK_BOOTTIME),patch.object(A,'log'):
            alarm=A.RegistrationWake()
            self.addCleanup(alarm.close)
            self.assertIsNotNone(alarm.fd)
            alarm.plan(A.elapsed()+.05)
            self.assertEqual(select.select([alarm.fd],[],[],1)[0],[alarm.fd])
            alarm.consume()
            self.assertIsNone(alarm.due)
            self.assertFalse(select.select([alarm.fd],[],[],.01)[0])
            alarm.plan(A.elapsed()+10)
            alarm.plan(None)
            self.assertIsNone(alarm.due)

    def test_older_python_nonwaking_timerfd(self):
        with patch.object(A.RegistrationWake,'CLOCK',time.CLOCK_BOOTTIME),patch.object(A,'log'):
            alarm=object.__new__(A.RegistrationWake)
            alarm.fd=alarm.due=alarm.lease=None
            self.addCleanup(alarm.close)
            alarm._older_python(os.O_CLOEXEC|os.O_NONBLOCK)
            alarm.plan(A.elapsed()+.03)
            self.assertEqual(select.select([alarm.fd],[],[],1)[0],[alarm.fd])
            alarm.consume()
            self.assertIsNone(alarm.due)


if __name__=='__main__':unittest.main()
