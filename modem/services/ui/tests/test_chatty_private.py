# SPDX-License-Identifier: GPL-3.0-or-later
"""Build the real Chatty MM/notification client against a private replay bus."""
from pathlib import Path
import argparse
import json
import queue
import threading
import shlex
import sqlite3
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent


def compile_client(build, out):
    entry = next(command for command in json.loads((build/'compile_commands.json').read_text())
                 if command['file'].endswith('/tests/mm-account.c'))
    cmd = shlex.split(entry['command'])
    obj = out / 'private.o'
    cmd[cmd.index(entry['file'])] = str(HERE / 'chatty-private.c')
    cmd[cmd.index('-o') + 1] = str(obj)
    for flag in ('-MT', '-MF'):
        if flag in cmd:
            cmd[cmd.index(flag) + 1] = str(obj if flag == '-MT' else out/'private.d')
    subprocess.run(cmd, check=True, cwd=build)
    lines = subprocess.check_output(['ninja', '-t', 'commands', 'tests/mm-account'],
                                    cwd=build, text=True).splitlines()
    link = shlex.split(lines[-1])
    link[link.index(entry['output'])] = str(obj)
    binary = out / 'private'
    link[link.index('-o') + 1] = str(binary)
    subprocess.run(link, check=True, cwd=build)
    return binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('build', type=Path, help='Chatty build tree with tests/mm-account built')
    parser.add_argument('native', type=Path, help='native tree with opt-in private replay binary built')
    args = parser.parse_args()
    sys.path.insert(0, str(args.native.resolve() / 'tests'))
    sys.dont_write_bytecode = True
    from private_fixture import fixture, MSG
    with tempfile.TemporaryDirectory() as directory:
        out = Path(directory)
        binary = compile_client(args.build.resolve(), out)
        with fixture() as f:
            f.line(1, 8, 'home')
            env = dict(f.environment, HOME=directory, XDG_RUNTIME_DIR=directory,
                       GSETTINGS_SCHEMA_DIR=str(args.build.resolve() / 'data'),
                       XDG_CONFIG_HOME=directory+'/config', XDG_CACHE_HOME=directory+'/cache',
                       XDG_DATA_HOME=directory+'/data', GSETTINGS_BACKEND='memory',
                       GTK_A11Y='none', GIO_USE_VFS='local', G_DEBUG='fatal-criticals')
            with subprocess.Popen([binary, directory], env=env, stdout=subprocess.PIPE,
                                  text=True) as client:
                lines = queue.Queue()

                def reader():
                    for line in client.stdout:
                        lines.put(line.strip())
                    lines.put(None)

                thread = threading.Thread(target=reader)
                thread.start()
                stage = 0
                try:
                    while True:
                        line = lines.get(timeout=10)
                        if line is None:
                            break
                        if line == 'RESTART':
                            assert stage == 0
                            deleted = [(path, args[0]) for path, iface, name, _, args in f.take()
                                       if iface == MSG and name == 'Deleted']
                            assert len(deleted) == len(set(deleted)) == 3, deleted
                            assert tuple(f.test('Stats')) == (1, 0)
                            f.shutdown()
                            stage = 1
                        elif line == 'RETIRED':
                            assert stage == 1
                            f.start()
                            f.line(1, 8, 'home')
                            f.line(2, 17, 'home')
                            stage = 2
                        else:
                            print(line, flush=True)
                    assert client.wait(timeout=5) == 0
                    assert stage == 2 and tuple(f.test('Stats')) == (0, 0)
                finally:
                    if client.poll() is None:
                        client.terminate()
                    thread.join(timeout=3)
        with sqlite3.connect(out/'private.db') as db:
            rows = db.execute('SELECT line_id, label FROM chatty_sms_lines_v1').fetchall()
            assert len(rows) == 3, rows
            assert len(set(rows)) == 2, rows
            assert all('fixture-line-' not in label for _, label in rows)
            assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
        print('PASS same-contact history, one send, exact deletes, SQLite integrity')


if __name__ == '__main__':
    main()
