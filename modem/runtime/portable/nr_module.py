"""Pin the qualified dual-SIM mode and NR extension of the private #16609 set."""
import stat

import payload as p
import runtime as rt

PRIMARY = "21683fc7fb7d37b9cf582b9a93600063b4bd70abf4150d805033514a631e6508"
BUILD_ID = "b52b2882e892a2c43e04619d661af01c7ab48684"
SET = "54910e6a918c5d6d00a833436cd820a186cad928bdbcd601892be73e37ce0ad5"
LAUNCHER = "cbd07dc657f7476651cc646c5bb40c0df92b595669b81f3c10e605b834b3ed0f"
OLD_GROUP = "53547a04a86aad4316561d21dd97d649122b9b3f059da2f60e5c328370c006c3"
NEW_GROUP = "7fba4e02851389bb055e6297b31fcb7ccd58b41e8b755037d2b1d8b35201187b"
COMPATIBLE_VERSION = "0.2.1+rust.7"


def check_group(index, expected):
    """Reproduce the launcher's binary-set check independently of the per-file pins."""
    doc = p.decode(index)
    hashes = doc["sha256"]
    binary = sorted(set(hashes) - {"runtime.params"})
    identity = [doc["release"], doc["version"], *(n + "=" + hashes[n] for n in binary)]
    p.need(p.digest("\n".join(identity).encode("ascii")) == expected, "nr-binary-group")


def stage(tree, module, expected, *, run, launcher, trial, replace, add):
    # This function is called only after parse_proto has verified every
    # original digest. Do not select an arbitrary file or a second profile.
    path = run + rt.GROUP + "/runtime.ko"
    config = run + rt.KERNEL_SET
    p.need(expected.get(path) == rt.PRIMARY and
           expected.get(config) == "9bbd1560c64f19fa88e36c94af851c22a4125488d570df9ddd4f99d8c86c48d1",
           "unexpected-kernel-base")
    st = module.lstat()
    p.need(stat.S_ISREG(st.st_mode) and not st.st_mode & 0o077 and st.st_size == 59285864,
           "nr-input")
    data = module.read_bytes()
    p.need(p.digest(data) == PRIMARY and data.count(rt.MODULE_NOTE[:16] + bytes.fromhex(BUILD_ID)) == 1,
           "nr-module")
    p.need(tree[launcher].data == tree[trial].data, "nr-launcher-alias")
    check_group(tree[config].data, OLD_GROUP)
    for name in (launcher, trial, config):
        entry = tree[name]
        p.need(entry.mode == 0o100600, "nr-pinned-mode")
        updated = replace(entry.data, rt.PRIMARY.encode(), PRIMARY.encode())
        if name != config:
            updated = replace(updated, OLD_GROUP.encode(), NEW_GROUP.encode())
            compile(updated, "a22x-modem", "exec")
        add(tree, name, updated, 0o600)
    check_group(tree[config].data, NEW_GROUP)
    p.need(p.digest(tree[config].data) == SET and tree[path].mode == 0o100600, "nr-kernel-set")
    add(tree, path, data, 0o600)
    return {**expected, path: PRIMARY, config: SET}


def pin_runtime(tree, *, run, launcher, trial, replace, add):
    # Keep the older selectors, recovered BOOT and package files unchanged.
    check_group(tree[run + rt.KERNEL_SET].data, NEW_GROUP)
    for name in (launcher, trial):
        p.need(p.digest(tree[name].data) == LAUNCHER, "nr-launcher")
    key = run + "libexec/a22x-runtime.py"
    source = tree[key].data
    source = replace(source, rt.PRIMARY.encode(), PRIMARY.encode())
    source = replace(source, rt.MODULE_NOTE[16:].hex().encode(), BUILD_ID.encode())
    marker = b'report["n084_loaded"]'
    p.need(source.count(marker) == 2, "nr-report")
    source = source.replace(marker, b'report["n086_loaded"]')
    compile(source, "a22x-runtime.py", "exec")
    add(tree, key, source, stat.S_IMODE(tree[key].mode))
    manifest = run + "MANIFEST.json"
    inventory = p.decode(tree[manifest].data)
    inventory[key] = p.digest(source)
    p.need(inventory == {name: p.digest(entry.data) for name, entry in tree.items()
                         if name != manifest and stat.S_ISREG(entry.mode)}, "nr-inventory")
    add(tree, manifest, p.canonical(inventory), 0o600)
