# SPDX-License-Identifier: GPL-2.0-or-later
"""Only synthetic records and descriptors. Do not inspect any host or device bus."""
from pathlib import Path
import os
import stat
import sys
import unittest
from types import SimpleNamespace
from unittest.mock import patch, call
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import mm_generation as m


def state(n):
    return (f't_first={n // 1000000 & 0xffffffff} blocked=0 error=0 stop=0 finished=0\n'
            f'd17d_v=1 d17q_v=1 d17d_run={n} d17e_run={n} sample=0x9 other=-2\n').encode()


N = (1 << 53) + 77
S = state(N)
META = dict(st_uid=0, st_gid=0, st_mode=stat.S_IFREG | 0o400, st_nlink=1, st_dev=9, st_ino=10)


class Generation(unittest.TestCase):
    def test_exact_width_and_no_rounding(self):
        for run in (1_000_000, N, (1 << 63) + 7, (1 << 64)-2):
            self.assertEqual(m._healthy(state(run)), run)
        for run in (0, 1, (1 << 32)*1000000, (1 << 64)-1, 1 << 64):
            self.assertRaises(ValueError, m._healthy, state(run))
        long = S[:-1]
        while len(long) < 8050:
            long += b' k%d=0' % len(long)
        self.assertEqual(m._healthy(long+b'\n'), N)

    def test_health_and_versions(self):
        for key in (b'stop', b'finished', b'error', b'blocked'):
            for bad in (b'1', b'-1', b'0x0'):
                self.assertRaises(ValueError, m._healthy, S.replace(key+b'=0', key+b'='+bad))
        for key in (b't_first', b'd17d_v', b'd17q_v', b'd17d_run', b'd17e_run'):
            self.assertRaises(ValueError, m._healthy, S.replace(key+b'=', key+b'=2'))
            self.assertRaises(ValueError, m._healthy, S.replace(key, b'absent'))

    def test_format_fail_closed(self):
        for item in (b'', None, S.decode(), S[:-1], S+b'\n', S.replace(b' ', b'\t'),
                     S+b'stop=0\n', S+b'sample=7\n', S+b'x=08\n', S+b'x=0xF\n',
                     S+b'x=-0\n', S+b'x=-2147483649\n', S+b'x=18446744073709551616\n',
                     S+b'x=0x100000000\n', S+b'z'*8192, S+b'\x00\n', S+b'%s=0\n'% (b'x'*64)):
            with self.assertRaisesRegex(ValueError, '^mm-generation$'):
                m._healthy(item)

    def test_inodes_and_modes(self):
        self.assertEqual(m._identity(SimpleNamespace(**META)), (9,10))
        for field,value in (('st_uid',1), ('st_gid',1), ('st_nlink',2),
                            ('st_mode',stat.S_IFDIR|0o400), ('st_mode',stat.S_IFREG|0o600),
                            ('st_mode',stat.S_IFLNK|0o400), ('st_mode',stat.S_IFREG|0o444)):
            self.assertRaises(ValueError, m._identity, SimpleNamespace(**{**META,field:value}))

    def pair(self, samples, switch=False):
        first=SimpleNamespace(**META)
        other=SimpleNamespace(**{**META, 'st_ino':11}) if switch else first
        with patch.object(m,'os') as io:
            for key in ('O_RDONLY','O_CLOEXEC','O_NOFOLLOW','O_NONBLOCK'):
                setattr(io,key,getattr(os,key))
            io.path.realpath.return_value=m._STATE
            io.getuid.return_value=io.geteuid.return_value=0
            io.lstat.return_value=first
            io.fstat.side_effect=[first,first,other,other]
            io.open.side_effect=[12,13]
            io.read.side_effect=samples
            try:
                pair=m.mm_run_pair()
                self.assertEqual(io.open.call_count,2)
                for args,_ in io.open.call_args_list:
                    self.assertEqual(args,(m._STATE,os.O_RDONLY|os.O_CLOEXEC|os.O_NOFOLLOW|os.O_NONBLOCK))
                self.assertEqual(io.read.call_args_list,[call(12,8193),call(12,1),call(13,8193),call(13,1)])
                return pair
            finally:
                self.assertEqual(io.close.call_count,io.open.call_count)
                io.write.assert_not_called()

    def test_two_independent_reads(self):
        self.assertEqual(self.pair([S,b'',S,b'']),(N,N))
        changed=state(N+1)
        self.assertEqual(N//1000000,(N+1)//1000000)
        self.assertRaises(ValueError,self.pair,[S,b'',changed,b''])
        self.assertRaises(ValueError,self.pair,[S,b'',S,b''],True)
        self.assertRaises(ValueError,self.pair,[S,b'1'])
        self.assertRaises(ValueError,self.pair,[S,b'',OSError('raw input')])

    def test_preconditions_before_open(self):
        for uid,path in ((1000,m._STATE), (0,'/tmp/other')):
            with patch.object(m,'os') as io:
                io.getuid.return_value=io.geteuid.return_value=uid
                io.path.realpath.return_value=path
                self.assertRaises(ValueError,m.mm_run_pair)
                io.open.assert_not_called()

if __name__ == '__main__':
    unittest.main()
