"""Host-only D18 reference for offline differential tests.

No Modemd constructor, bus, sysfs or modem I/O is needed for registration.
"""
import argparse
import hashlib
import io
import importlib.util
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace

HERE = Path(__file__).resolve().parents[1]
REPOSITORY = HERE.parents[2]
RELATIVE = Path("packaging/a22x/modem-userspace/root-usr/lib/a22x/lib")
PACKAGE = REPOSITORY / RELATIVE
DAEMON = Path("a22x-d17-auto-v1/a22x-modemd.py")
PROFILE = DAEMON.parent / "lib/sim2_profile.py"
DAEMON_SHA = "aee314f7f40df1b30cc0125d9d75851b69d5a447d13cac0726ee9d7da85d3acd"
PROFILE_SHA = "5500be40b329615137aac1f282567451e739081b23df00c4cd5b023e689bdfb9"


@dataclass(frozen=True)
class Snapshot:
    commit: str
    daemon: str
    profile: str
    sms_sha: str | None = None


SOURCES = {
    "baseline": Snapshot("6955f59d1f476ba40438ac3a0b681daceb66eb89", DAEMON_SHA, PROFILE_SHA),
    "candidate": Snapshot("fe8187b4065e98ed7691ea7cac18d977aae78b62",
        "3726d8eee1d17c2aa65472a9b882f679a5b6eaeee6f02b25a8e050bbcc1d9bd2",
        "3e49b2d5c2ee8c6313a00ddbc5ee90f268f33a76a77f20ad06f3ca5748cce135"),
    "release-ack": Snapshot("4abbc1afda4e47e72f5648158054d706e5973876",
        "61d21d061eb8dcbcee544f05c200f436817cc9717d599fc8697c095e1e1e122a",
        "3e49b2d5c2ee8c6313a00ddbc5ee90f268f33a76a77f20ad06f3ca5748cce135",
        "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1"),
    "voice-ack": Snapshot("7bc1f2387bb99b9939a1c3d1d4ef1739cb0bc08e",
        "9ab808f53c1fa404eb45f60f2b0c7ae80884712e7825b539a8ffd14556082a26",
        "3e49b2d5c2ee8c6313a00ddbc5ee90f268f33a76a77f20ad06f3ca5748cce135",
        "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1"),
    "sms-ack": Snapshot("c8bd2c0c827131684137935f0578dc3f0aee2ffb",
        "e83c8c0d4091ee8775919b4792d841c31d7cb0e2978c0a292665c5ae7650d058",
        "3e49b2d5c2ee8c6313a00ddbc5ee90f268f33a76a77f20ad06f3ca5748cce135",
        "8568b46ce5030a411ff0877922c551321d4e6d9c84354a339d16945e1beea1f1"),
}
HELPERS = {
    "a22x_sms": (Path("a22x-modem/a22x_sms.py"),
                 "9cc32f59d6ef4a2e0277a90393bbe6e63cc8a965b08bf6098ee70c12fa35999f"),
    "a22x_mms": (Path("a22x-modem/a22x_mms.py"),
                 "5de30b17bf2f858da83ae8ae73b860ace01f5f14efdd64ce6fde9f986903e0ba"),
    "dialplan": (Path("a22x-volte/dialplan.py"),
                 "8b2636b3638effce90fcc7d2f84acd1300116b481d1de3bbe335054405a03cad"),
}


def options(parser):
    parser.add_argument("--reference", choices=SOURCES, default="baseline")
    kind = parser.add_mutually_exclusive_group()
    kind.add_argument("--tree", type=Path, help="repository or archive root containing packaging/")
    kind.add_argument("--git-snapshot", action="store_true",
                      help="read fixed blobs from the selected commit in the current repository")
    return parser


def selection(args):
    return Source(args.reference, args.tree, args.git_snapshot)


def _execute(path, data, name):
    # Compile precisely the checked bytes. A pyc from an adjacent tree must
    # never silently replace the requested reference.
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    exec(compile(data, str(path), "exec"), module.__dict__)
    return module


def _check(path, digest, data):
    if hashlib.sha256(data).hexdigest() != digest:
        raise RuntimeError(f"unqualified source: {path.name}; select --git-snapshot or the exact --tree")
    return data


def load(path, digest, name):
    # Kept for callers that supply a single additional pinned Python fixture.
    data = _check(path, digest, path.read_bytes())
    sys.path.insert(0, str(PACKAGE / "a22x-modem"))
    return _execute(path, data, name)


@dataclass(frozen=True)
class Source:
    name: str = "baseline"
    tree: Path | None = None
    git_snapshot: bool = False

    def __post_init__(self):
        if self.name not in SOURCES or (self.tree is not None and self.git_snapshot):
            raise ValueError("one known reference and one source are required")

    def evidence(self):
        ref = SOURCES[self.name]
        return dict(reference=self.name, pinned_commit=ref.commit, daemon=ref.daemon,
                    profile=ref.profile, sms_sha=self.files()["a22x_sms"][1],
                    origin="git" if self.git_snapshot else "tree")

    def read(self, relpath, digest):
        if self.git_snapshot:
            spec = f"{SOURCES[self.name].commit}:{RELATIVE / relpath}"
            data = subprocess.run(["git", "-C", REPOSITORY, "cat-file", "blob", spec],
                                  check=True, stdout=subprocess.PIPE, timeout=10).stdout
        else:
            data = ((self.tree or REPOSITORY) / RELATIVE / relpath).read_bytes()
        return _check(relpath, digest, data)

    def files(self):
        source = SOURCES[self.name]
        files = {**HELPERS, "reference_d18": (DAEMON, source.daemon),
                 "reference_profile": (PROFILE, source.profile)}
        if source.sms_sha is not None:
            files["a22x_sms"] = (HELPERS["a22x_sms"][0],source.sms_sha)
        return files

    def modules(self):
        files = self.files()
        # Validate all five sources before executing any fixture code. The
        # only imported local helpers are already loaded from that same set.
        data = {name: self.read(path, sha) for name, (path, sha) in files.items()}
        root = (self.tree or REPOSITORY).resolve() / RELATIVE
        saved = list(sys.path)
        try:
            modules = {name: _execute(root / files[name][0], data[name], name)
                       for name in files}
        finally:
            sys.path[:] = saved
        return modules["reference_d18"], modules["reference_profile"]


def oracle(source=Source()):
    return source.modules()


def replay(lines, daemon, profile):
    def new():
        return profile.AutomaticProfile(SimpleNamespace(clock=lambda: now), None, False)

    previous, registration = None, new()
    for row in lines:
        if row == b"reset\n":
            previous, registration = None, new()
            continue
        stamp, sample = row.split(b" ", 1)
        now = int(stamp)
        observation = daemon.slot2_v2(sample.decode("latin1"))
        if observation is None:
            yield b"invalid\n"
        elif previous and not daemon.slot2_follows(previous, observation):
            yield b"regression\n"
        else:
            previous = observation
            yield (registration.registered(observation) or "wait").encode() + b"\n"


if __name__ == "__main__":
    selected = selection(options(argparse.ArgumentParser()).parse_args())
    output = io.BufferedWriter(sys.stdout.buffer.raw, buffer_size=8192)
    for response in replay(sys.stdin.buffer, *oracle(selected)):
        output.write(response)
    output.flush()
