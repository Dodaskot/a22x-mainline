"""Offline unit tests. Every role, payload and sample approval is synthetic."""
from dataclasses import replace
from hashlib import sha256
import json
from pathlib import Path
import runpy
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
kit = runpy.run_path(str(HERE/"kit.py"))
reject = kit["Refused"]
table = "service_table.bin"
header = "header.h"
preload = "preload.inc"
message = "message.inc"
build = b"# synthetic build input\nobj-m += example.o\nexample-y := service_table.o\n"


def pin(value):
    return sha256(value).hexdigest()


def encode(record):
    return json.dumps(record, sort_keys=True, separators=(",", ":")).encode("ascii")


def role_hash(names):
    return pin(("\n".join(sorted(names)) + "\n").encode("ascii"))


def inputs():
    data = bytes(range(41))
    digest = pin(data).encode("ascii")
    return {
        table: data,
        header: b"#define SB_TEMPLATE_BYTES 41U\n#define SB_TEMPLATE_SHA256 \"" + digest + b"\"\n",
        preload: (b" static const u8 expected_sha[32]={" +
                  b",".join(b"0x" + digest[i:i+2] for i in range(0, 64, 2)) + b"};\n"),
        message: b"#define SMS_TEST_ARMED 0\n",
        "example.c": b"/* synthetic input */\n",
    }


def demo_record(values):
    return dict(schema="a22x-source-v1", epoch=pin(b"test run"), board="example",
                kernel=["test release", "test version"],
                files={name: [len(v), pin(v)] for name, v in values.items()})


def local_profile(**changes):
    defaults = dict(tag="tcp", board="example", table_bytes=41, makefile_sha256=pin(build))
    return kit["recipe"](**(defaults | changes))


class Checks(unittest.TestCase):
    def setUp(self):
        self.values = inputs()
        self.adapters = {name:(HERE/name).read_bytes() for name in ("local-table.mk", "service_table.S")}
        self.adapters["Makefile"] = build
        self.record = demo_record(self.values)
        self.raw = encode(self.record)
        self.profile = local_profile()
        self.auth = self.profile.Authority(self.record["epoch"], tuple(self.record["kernel"]), pin(self.raw))
        # A small test-only layout exercises the verifier without distributing a role list.
        names = sorted(self.values)
        self.layout = kit["_Layout"](len(names), role_hash(names), names.index(header),
                                     names.index(preload), names.index(message))

    def try_map(self, raw=None, auth=None, adapters=None, reader=None):
        return kit["_assemble"](self.raw if raw is None else raw,
                                self.auth if auth is None else auth,
                                self.adapters if adapters is None else adapters,
                                (lambda n,s:self.values[n]) if reader is None else reader,
                                self.profile, self.layout)

    def signed(self, data, reader=None):
        return self.try_map(raw=data, auth=replace(self.auth, source_sha256=pin(data)), reader=reader)

    def repinned(self, changes):
        values = self.values | changes
        return self.signed(encode(demo_record(values)), lambda name,size:values[name])

    def test_public_layouts_are_distinct(self):
        profiles = [local_profile(tag=t) for t in ("tcp","events","inbox")]
        self.assertEqual([p.ROLE_COUNT for p in profiles], [6609,6612,6613])
        self.assertEqual(len({p.ROLE_DIGEST for p in profiles}), 3)
        for profile in profiles:
            self.assertRegex(profile.ROLE_DIGEST, r"^[a-f0-9]{64}$")
            with self.assertRaisesRegex(reject, "role-shape"):
                profile.prepare(self.raw, self.auth, self.adapters, lambda n,s:self.values[n])
            with self.assertRaisesRegex(reject, "role-shape"):
                kit["prepare"](self.raw, self.auth, self.adapters,
                               lambda n,s:self.values[n], profile=profile)

    def test_profile_contract(self):
        for changes in (dict(tag="other"), dict(tag=[]), dict(board=""), dict(table_bytes=True),
                        dict(table_bytes=0), dict(table_bytes=1<<31), dict(makefile_sha256=None)):
            with self.assertRaises(reject):
                local_profile(**changes)

    def test_integrity_before_reads(self):
        accesses = []
        def read(name,size):
            accesses.append(name)
            return self.values[name]
        for raw in (b"", self.raw+b" ", encode(self.record | {"board":"other"})):
            with self.assertRaises(reject):
                self.try_map(raw=raw, reader=read)
        for changes in (dict(kernel=("", "x")), dict(epoch=pin(b"other")), dict(kernel=("a","b")),
                        dict(epoch=None), dict(source_sha256="garbage")):
            with self.assertRaises(reject):
                self.try_map(auth=replace(self.auth,**changes), reader=read)
        for name in self.adapters:
            with self.assertRaisesRegex(reject, "kit-changed"):
                self.try_map(adapters=self.adapters | {name:b"different"}, reader=read)
        self.assertEqual(accesses, [])

    def test_bad_manifest_shape(self):
        for raw in (b"{", b"[]", b"\xff", b"["*1500 + b"]"*1500, b"x"*((2<<20)+1),
                    b'{"board":"other",'+self.raw[1:], b'{"n":NaN}', b'{"n":Infinity}',
                    self.raw.replace(b'"files":{',b'"files":{"x":1,"x":1,',1)):
            with self.assertRaises(reject):
                self.signed(raw)
        for changes in (dict(schema="unknown"),dict(board="other"),dict(note="extra"),
                        dict(kernel=["x","y"]),dict(files=[]),dict(files={}),dict(epoch="invalid")):
            with self.assertRaises(reject):
                self.signed(encode(self.record | changes))

    def test_reject_file_shape_and_size(self):
        for item in ([True,pin(b"")],[0,pin(b"")],[1,None],[1,"A"*64],[2,"x"],[1<<31,pin(b"")],
                     [0.125,pin(b"")],["1",pin(b"")],[],None):
            files = self.record["files"] | {table:item}
            with self.assertRaisesRegex(reject,"file-pin"):
                self.signed(encode(self.record | {"files":files}))
        files = {f"x{i}.h":[96<<20,pin(b"x")] for i in range(6)}
        with self.assertRaisesRegex(reject,"combined-size"):
            self.signed(encode(self.record | {"files":files}))
        with self.assertRaisesRegex(reject,"table-size"):
            self.repinned({table:b"small"})

    def test_missing_extra_or_renamed_role(self):
        for new in ("sms_test_private.inc", "extra.h", "sub/file.c", "../file.h",
                    "example.o", "header.h ", ".cmd", "Makefile", "other.bin"):
            values = dict(self.values)
            values[new] = values.pop("example.c")
            with self.assertRaisesRegex(reject,"role-"):
                self.signed(encode(demo_record(values)))
        for values in (self.values | {"stale.c":b"extra"}, {table:self.values[table]}):
            with self.assertRaisesRegex(reject,"role-"):
                self.signed(encode(demo_record(values)))
        for adapters in (self.adapters | {"unexpected.h":b"x"}, {}, None):
            if adapters is None:
                adapters = []
            with self.assertRaisesRegex(reject,"kit-roles"):
                self.try_map(adapters=adapters)

    def test_callback_once_and_snapshot_immutable(self):
        seen = []
        def read(name,size):
            self.assertEqual(size,len(self.values[name]))
            seen.append(name)
            return self.values[name]
        self.values["unlisted.h"] = b"excluded"
        result = self.try_map(reader=read)
        self.assertEqual(seen, sorted(self.record["files"]))
        self.assertNotIn("unlisted.h",result)
        self.assertEqual(set(result),set(seen)|{"Makefile","service_table.S"})
        with self.assertRaises(TypeError):
            result[table] = b"changed"
        self.values[table] = b"replaced"
        self.assertEqual(result[table], bytes(range(41)))

    def test_read_errors_and_redaction(self):
        def fail(name,size):
            raise OSError("private reader detail")
        with self.assertRaisesRegex(reject,"^local-unavailable$") as caught:
            self.try_map(reader=fail)
        self.assertTrue(caught.exception.__suppress_context__)
        self.assertNotIn(self.auth.epoch,repr(self.auth))
        self.assertNotIn(self.profile.makefile_sha256,repr(self.profile))
        for value in (None, b"", bytearray(b"example")):
            with self.assertRaisesRegex(reject,"local-changed"):
                self.try_map(reader=lambda n,s:value)

    def test_cross_owner_same_length(self):
        for key in self.values:
            with self.assertRaisesRegex(reject,"local-changed"):
                self.try_map(reader=lambda n,s:b"x"*s if n == key else self.values[n])
        with self.assertRaisesRegex(reject,"approval-mismatch"):
            self.try_map(raw=encode(demo_record(self.values | {table:b"x"*41})))

    def test_table_matches_both_references(self):
        for pair in ({table:b"x"*41}, {header:self.values[header].replace(b"41U",b"43U")},
                     {header:self.values[header]+b"#undef SB_TEMPLATE_BYTES\n"},
                     {header:self.values[header]+b" #define SB_TEMPLATE_SHA256 0\n"},
                     {header:self.values[header]*2}):
            with self.assertRaisesRegex(reject,"table-contract"):
                self.repinned(pair)
        for bad in (self.values[preload]*2, self.values[preload].replace(b"0x",b"0y",1)):
            with self.assertRaisesRegex(reject,"preload-contract"):
                self.repinned({preload:bad})

    def test_fixture_refused_even_under_a_new_approval(self):
        for marker in (b'#include "sms_test_private.inc"',b"#undef SMS_TEST_ARMED",
                       b"sms_data", b"sms_tpdu", b"&send,", b"#define SMS_TEST_ARMED 1"):
            with self.assertRaisesRegex(reject,"sms-contract"):
                self.repinned({message:self.values[message]+marker+b"\n"})
        with self.assertRaisesRegex(reject,"sms-contract"):
            self.repinned({"example.c":b'#include "sms_test_private.inc"\n'})
        with self.assertRaisesRegex(reject,"sms-contract"):
            self.repinned({message:b"#define SMS_TEST_ARMED 1\n"})

    def test_release_source_binding_and_separate_approval(self):
        def release(**changes):
            return encode(self.record | dict(schema="a22x-release-v1",source=pin(self.raw),
                                             files={"test.out":[1,pin(b"x")]}) | changes)
        good = release()
        with self.assertRaisesRegex(reject,"approval-mismatch"):
            kit["_manifest"](good,self.auth,self.profile,release=True)
        for body in (release(source=pin(b"elsewhere")),release(epoch=pin(b"other")),
                     release(board="other"),release(schema="a22x-source-v1")):
            with self.assertRaises(reject):
                kit["_manifest"](body,replace(self.auth,release_sha256=pin(body)),self.profile,release=True)
        files = kit["_manifest"](good,replace(self.auth,release_sha256=pin(good)),
                                 self.profile,release=True)
        self.assertEqual(files,{"test.out":[1,pin(b"x")]})

    def test_empty_tree_only_no_build(self):
        result = self.try_map()
        self.assertEqual(result["Makefile"],build+b"\n"+self.adapters["local-table.mk"])
        self.assertIn(b"$(obj)/service_table.o: $(a22x_local_service_table)",result["Makefile"])
        self.assertIn(b"$(abspath $(src)/service_table.bin)",result["Makefile"])
        self.assertEqual(result["service_table.S"].count(b".incbin A22X_LOCAL_SERVICE_TABLE"),1)
        self.assertIn(b"#error",result["service_table.S"])
        with tempfile.TemporaryDirectory(dir=HERE) as name:
            tree = Path(name)
            self.assertFalse(any(tree.iterdir()))
            for role, payload in result.items():
                with (tree/role).open("xb") as file:
                    file.write(payload)
            self.assertEqual({file.name:file.read_bytes() for file in tree.iterdir()},result)
            with self.assertRaises(FileExistsError):
                (tree/"Makefile").open("xb")


class Removal(unittest.TestCase):
    def setUp(self):
        old = [b'#include "sms_test_private.inc"\n', b"sms_data\nsecond\n",
               b"sms_tpdu\n", b"&send,\n"]
        new = [b"#define SMS_TEST_ARMED 0\n", b"text_one\n", b"text_two\n", b"text_three\n"]
        self.source = b"".join(old)
        self.expected = new[0]+new[1]+b"\n"+new[2]+new[3]
        self.patch = b"".join(b"@@ edit @@\n" +
            b"".join(b"-"+line for line in before.splitlines(True)) + b"+"+after
            for before, after in zip(old,new))

    def run_patch(self, **args):
        defaults = dict(source=self.source,patch=self.patch,source_sha256=pin(self.source),
                        patch_sha256=pin(self.patch),output_sha256=pin(self.expected))
        return kit["remove_sms_fixture"](**(defaults | args))

    def test_four_edits_and_reversal(self):
        self.assertEqual(self.run_patch(),self.expected)
        self.assertEqual(self.source.count(b"\n"),self.expected.count(b"\n"))

    def test_input_and_output_pins(self):
        for key in ("source_sha256","patch_sha256","output_sha256"):
            with self.assertRaises(reject):
                self.run_patch(**{key:pin(b"unrelated")})

    def test_missing_repeated_or_malformed_edits(self):
        for patch in (self.patch.split(b"@@ edit @@\n")[-1],self.patch+self.patch,
                      self.patch.replace(b"-sms_data",b"-unknown"),
                      self.patch.replace(b"+text_two",b"+added\n+text_two")):
            with self.assertRaises(reject):
                self.run_patch(patch=patch,patch_sha256=pin(patch))
        doubled = self.source*2
        with self.assertRaisesRegex(reject,"patch-context"):
            self.run_patch(source=doubled,source_sha256=pin(doubled))

    def test_cannot_reenable_fixture(self):
        bad = self.patch.replace(b"ARMED 0",b"ARMED 1")
        with self.assertRaisesRegex(reject,"sms-contract"):
            self.run_patch(patch=bad,patch_sha256=pin(bad),
                           output_sha256=pin(self.expected.replace(b"ARMED 0",b"ARMED 1")))


if __name__ == "__main__":
    unittest.main(verbosity=2)
