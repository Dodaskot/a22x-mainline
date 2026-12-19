"""Generate offline expectations using the original independent ims_event function."""
import ast
import pathlib
import sys
import types

source, output = map(pathlib.Path, sys.argv[1:])
tree = ast.parse(source.read_bytes(), filename=str(source))
(function,) = [node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef) and node.name == 'ims_event']
# No daemon import, service startup, sysfs, D-Bus or external functions.
props = {'fixture': {'mm.Call': {}}}
context = {'PROPS': props, 'I': 'mm', 'print': lambda *args, **kw: None,
           'time': types.SimpleNamespace(monotonic_ns=lambda: 0)}
exec(compile(ast.Module([function], type_ignores=[]), str(source), 'exec'), context)
rows = []
for state in (1, 2, 3, 4, 7):
    props['fixture']['mm.Call']['State'] = types.SimpleNamespace(unpack=lambda: state)
    for eligible in (False, True):
        for label in ('progress', 'ringing', 'active', 'ended busy', 'ended declined',
                      'ended failed:session-lost', 'ended failed', 'ended local', 'ended remote',
                      'fallback not-a-full-number', 'fallback not-registered', 'fallback incoming-collision'):
            for key in ('3', '4'):
                line = 'out ' + key + ' ' + label
                events = []
                owner = types.SimpleNamespace(
                    ACTIVE=4, RINGING_OUT=2, RINGING_IN=3, TERMINATED=7,
                    multi_paths={}, multi_draining=False, ims_stopping=False, ims_pending_end=False,
                    ims_dial_key='3', volte_path='fixture', calls={'fixture': True}, volte_can_fallback=eligible,
                    call_state=lambda path, value, reason: events.append(f'{value}:{reason}'),
                    volte_fallback=lambda path: events.append('candidate'))
                context['ims_event'](owner, line)
                assert len(events) <= 1
                rows.append(f'{state}\t{int(eligible)}\t{line}\t{events[0] if events else "none"}\n')
output.write_text(''.join(rows), encoding='ascii')
print(f'oracle ims_event {len(rows)} rows')
