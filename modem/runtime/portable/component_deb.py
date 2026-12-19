# SPDX-License-Identifier: GPL-2.0-or-later
"""Shared exact file layout for independently staged, inactive components."""
import os
from pathlib import Path
import stat

import payload as p


def layout(data, executable, control):
    p.need(executable in data and all(
        not name.is_absolute() and ".." not in name.parts and name.parts[0] == "usr"
        for name in data), "component-inventory")
    dirs = {d for name in data for d in name.parents if d != Path(".")}
    size = len(dirs) + sum((len(content)+1023)//1024 for content in data.values())
    entries = {**data, Path("DEBIAN/control"): control(size)}
    dirs.add(Path("DEBIAN"))
    modes = {name: 0o755 if name == executable else 0o644 for name in entries}
    return entries, dirs, modes


def verify(folder, entries, dirs, modes, *, owner, create):
    if create:
        folder.mkdir(mode=0o755, exist_ok=False)
        for directory in sorted(dirs):
            (folder / directory).mkdir(mode=0o755)
            (folder / directory).chmod(0o755)
        for name, content in entries.items():
            with (folder / name).open("xb") as file:
                file.write(content)
                os.fchmod(file.fileno(), modes[name])
    p.metadata(folder.lstat(), owner, True)
    p.need({f.relative_to(folder) for f in folder.rglob("*")} == dirs | set(entries),
           "non-passive-component")
    for name in sorted(dirs | set(entries)):
        st = (folder / name).lstat()
        p.metadata(st, owner, name in dirs)
        p.need(stat.S_IMODE(st.st_mode) == modes.get(name, 0o755), "component-mode")
        if name in entries:
            limit = min(p.MAX_FILE, len(entries[name]))
            p.need(st.st_size == limit and p.read(folder, str(name), owner=owner, limit=limit) == entries[name],
                   "changed-component")
