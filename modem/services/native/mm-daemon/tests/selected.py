"""A real private bus and synthetic portable snapshot. No host paths or services."""
import argparse
import contextlib
import hashlib
import json
import os
import functools
import subprocess
import tempfile
import tomllib
from pathlib import Path
import sys

from staged import (EXT, HERE, M1, M2, MM, MROOT, OF, OM, PROGRAM, RUN, SYSROOT,
                    fixture, prepare, refused, sha, snapshot, wait)
from private_fixture import launch, stop, MSG, SMS, VOICE
from runner import command
from n084 import Nodes, Deferred, draft, own, CORE
from owner_trial_masked import metadata

EXPECTED = "72fc0068d254b9381833c4914fa81a16449cb4bef8942c9346733ea15539e0c3"
MANAGER = HERE.parent/"tests/owner_service_manager.py"
PROFILE = HERE/"profile"
DROP = b"[Service]\nExecCondition=/bin/sh /run/a22x/libexec/a22x-layout %n\n"


def checked_unit(samples):
    assert hashlib.sha256(samples["projected_unit"].encode()).hexdigest()==samples["unit_sha256"]
    assert sha(PROFILE/"a22x-modemd.service.in")=="d3d2455471d3ced1e677c16ad5eab07d7a1a8fae8fb7a6d0243026d70e8c13ac"
    assert sha(PROFILE/"a22x-sms-store.service.in")=="a19d8edfe85d8ccacf35133cb1e2db8e1e4a73a4c03c6f8cc44bc557d48687fe"
    return (PROFILE/"a22x-modemd.service.in").read_bytes()


def encoded(value):
    return json.dumps(value, separators=(",", ":"), sort_keys=True).encode()+b"\n"


def put(file, data, mode=0o644):
    file.parent.mkdir(parents=True,exist_ok=True)
    file.write_bytes(data)
    file.chmod(mode)


HELPERS=("lib/a22x-modem/a22x-voice","libexec/a22x-hfp/a22x-hfp-bridge","libexec/a22x-hfp/hfp-select")
@functools.cache
def stand_in():
    with tempfile.TemporaryDirectory(prefix="a22x-mm-audio-build-") as path:
        helper=Path(path)/"helper"
        subprocess.run(["rustc","--edition=2021","-Copt-level=s","-Cstrip=symbols",
                        HERE/"tests/audio_helper.rs","-o",helper],check=True)
        return helper.read_bytes()

def snapshot_files(root,sample,unit):
    current=root/"run/a22x-selected"
    base=json.loads(sample["base"])
    stub=stand_in()
    put(root/"audio-test-only",b"A22x isolated synthetic audio\n",0o600)
    put(root/"usr/bin/systemd-inhibit",stub,0o755)
    put(root/"usr/bin/ip",stub,0o755)
    put(root/"usr/sbin/xtables-nft-multi",stub,0o755)
    (root/"usr/sbin/ip").symlink_to("../bin/ip")
    (root/"etc/alternatives").mkdir(parents=True)
    for name in ("iptables","ip6tables"):
        (root/"usr/sbin"/name).symlink_to(f"/etc/alternatives/{name}")
        (root/"etc/alternatives"/name).symlink_to(f"/usr/sbin/{name}-nft")
        (root/"usr/sbin"/(name+"-nft")).symlink_to("xtables-nft-multi")
    (root/"sys/class/net").mkdir(parents=True)
    (root/"sys/class/net/a22x0").symlink_to("../../devices/virtual/net/a22x0")
    put(root/"sys/devices/virtual/net/a22x0/ifalias",b"test 2001:db8::11 v4=192.0.2.3 dns4=192.0.2.7\n")
    put(root/"sys/devices/virtual/net/a22x0/ifindex",b"11\n",0o444)
    put(root/"proc/sys/net/ipv6/conf/a22x0/addr_gen_mode",b"1\n")
    put(root/"etc/a22x/data-sim",b"1\n")
    put(root/"n084/data_lane",b"lane=0 phase=5 want=0 step=0 fail=0 switches=0\n",0o600)
    state=root/"n084/state"
    put(state,state.read_bytes()+b"pdn=5\n",0o400)
    for name in ("home_head_v1", "dual_v1", "home_v1"):
        put(root/"n084"/name,b"invalid\n",0o400)
    os.mkfifo(root/"n084/home_request_v1",0o600)
    mbpi=root/"usr/share/mobile-broadband-provider-info"
    put(mbpi/"serviceproviders.xml",b'<r><network-id mcc="001" mnc="01"/></r>\n')
    put(mbpi/"apns-conf.xml",b'<apns><apn mcc="001" mnc="01" apn="attach.test" type="default,supl"/></apns>\n')
    for name in base["files"]:
        if name in HELPERS:
            put(current/name,stub,0o755)
            base["files"][name]={"sha256":sha(current/name),"size":len(stub)}
            continue
        if name=="lib/a22x-d17-auto-v1/a22x-modemd.py":
            name="lib/a22x-modem/a22x-modemd.py"
        put(current/name,b"x",0o644 if name.endswith(".py") else 0o755)
    put(current/"runtime.json",encoded(base))
    for lane in ("a22x-volte","a22x-volte2"):
        put(current/"lib"/lane/"media-stock.json",b'{"fixture":{"unused":[null,0,true]},"data_profiles_v1":{"00101":["ipv4v6","data.test"]}}\n',0o600)
    elf=current/"libexec/a22x-mm/a22x-modemd"
    put(elf,PROGRAM.read_bytes(),0o755)
    desc=json.loads(sample["desc"])
    desc["version"]=tomllib.loads((HERE/"Cargo.toml").read_text())["package"]["version"]
    desc["cargo_lock_sha256"]=sha(HERE/"Cargo.lock")
    desc["files"]["a22x-modemd"]={"sha256":sha(elf),"size":elf.stat().st_size}
    put(elf.parent/"component.json",encoded(desc))
    chosen=json.loads(sample["receipt_bytes"])
    chosen["manifest_sha256"]=sha(current/"runtime.json")
    chosen["mm_data_native"]=True
    chosen["mm_inbox_native"]=True
    chosen["mm_native_sha256"]=sha(elf.parent/"component.json")
    put(current/"selection.json",encoded(chosen))
    put(root/"run/a22x-selector.lock",sha(current/"selection.json").encode(),0o600)
    put(current/"mm.native",sample["marker"].encode())
    put(current/"mm.data.native",b"1\n")
    put(current/"mm.inbox.native",b"1\n")
    put(root/"run/systemd/system/a22x-sms-store.service",(PROFILE/"a22x-sms-store.service.in").read_bytes())
    put(root/"n084/inbox2",b"",0o600)
    os.mkfifo(root/"n084/inbox",0o600)
    policy=(PROFILE/"a22x-modemd.conf").read_bytes()
    put(root/"run/a22x/share/dbus-1/system.d/a22x-modemd.conf",policy)
    put(root/"etc/dbus-1/system.d/a22x-modemd.conf",policy)
    put(root/"run/systemd/system/a22x-modemd.service",unit)
    put(root/sample["drops"][0][1:],DROP)
    (root/"var/lib/a22x-mm-native").mkdir(mode=0o700,parents=True)
    return elf


@contextlib.contextmanager
def manager(f,kind,activation):
    proc,ready=launch([sys.executable,"-B",MANAGER,"--private-socket",str(f.socket),"--pid","2",
                       "--activation",activation,"--mm-unit",kind], f.environment)
    try:
        assert ready=="READY"
        yield
    finally:
        stop(proc)


def run(sample,unit,masked):
    denied=0
    with fixture(start=False,activatable=MM if masked else None,systemd_activation=masked) as f:
        nroot=prepare(f)
        if masked:
            mask,descriptor,cmdline=metadata(f)
        root=f.socket.parent
        elf=snapshot_files(root,sample,unit)
        f.command=command(elf)+["--private-socket",str(f.socket),"--selected-run-ns",str(RUN)]
        os.mkfifo(nroot/"command",0o600)
        reader=os.open(nroot/"command",os.O_RDWR|os.O_NONBLOCK|os.O_CLOEXEC)
        n=Nodes(nroot,reader)
        selected=root/"run/a22x-selected"
        journal=root/"var/lib/a22x-mm-native"
        activation="masked" if masked else "none"

        def deny():
            nonlocal denied
            refused(f,boundary=bool((nroot/"inbox2").read_bytes()))
            assert not f.bus.name_has_owner(MM)
            n.quiet(.01)
            denied+=1

        try:
            with manager(f,"ok",activation):
                f.start()
                assert f.bus.name_has_owner(MM)
                assert [snapshot(f)[0][m][3] for m in (M1,M2)]==[0x47,0x47]
                for modem,ifaces in f.mm(MROOT,OM,"GetManagedObjects").items():
                    assert MSG in ifaces and VOICE in ifaces
                own(f,MROOT,EXT,"Invoke",CORE+"Unauthorized","otosav",M1,1,M1,"Cancel",[])
                msg=draft(f,M2)
                request=Deferred(f,msg,SMS,"Send")
                assert not n.read(2,"040a02")
                n.call(2,"040a02039121f3"+"00"*8)
                assert n.read(2,"040101")
                n.call(2,"04010300000023")
                request.end()
                assert f.get(msg,SMS,"State")==5
                assert not list(journal.glob("pending.*"))
                # Changing the selected profile revokes the existing provider.
                put(selected/"mm.native",b"0\n")
                wait(lambda:f.service.poll() is not None)
                assert f.service.returncode==73
                f.shutdown()
                deny()
                put(selected/"mm.native",b"1\n")
                for name,invalid in [
                    (root/"run/a22x-selector.lock",b"0"*64),
                    (selected/"runtime.json",sample["base"].encode()+b"\n"),
                    (selected/"mm.inbox.native",b"0\n"),
                    (selected/"mm.data.native",b"0\n"),
                    (root/"usr/bin/ip",b"x"),
                    (root/"usr/sbin/xtables-nft-multi",b"x"),
                    (root/"run/systemd/system/a22x-sms-store.service",b"# other\n"),
                    (root/"run/a22x-sms-writer.lock",b"bad"),
                    (nroot/"inbox2",b"7 0 020000000002aaaa\n"),
                    (selected/"libexec/a22x-mm/component.json",b"{}\n"),
                    (selected/"selection.json",b'{"ofono":false,"ofono":true}\n'),
                    (selected/"bin/a22x-sim",b"y"),
                    (root/"usr/bin/systemd-inhibit",b"x"),
                    *((selected/name,b"x") for name in HELPERS),
                    (root/"etc/dbus-1/system.d/a22x-modemd.conf",b"<busconfig/>\n"),
                    (root/"run/systemd/system/a22x-modemd.service",unit.replace(b"Restart=no",b"Restart=on-failure")),
                    (root/sample["drops"][0][1:],DROP+b"\n"),
                ]:
                    before=name.read_bytes()
                    name.write_bytes(invalid)
                    deny()
                    name.write_bytes(before)
                receipt=selected/"selection.json"
                lock=root/"run/a22x-selector.lock"
                original=receipt.read_bytes()
                for key,bad in [(k,b) for k in ("mm_data_native","mm_inbox_native")
                                for b in (None,False,1,"true")]:
                    value=json.loads(original)
                    if bad is None:value.pop(key)
                    else:value[key]=bad
                    receipt.write_bytes(encoded(value))
                    lock.write_bytes(sha(receipt).encode())
                    deny()
                receipt.write_bytes(original)
                lock.write_bytes(sha(receipt).encode())
                for link in ("usr/sbin/ip","usr/sbin/iptables","usr/sbin/ip6tables","etc/alternatives/iptables",
                             "etc/alternatives/ip6tables","usr/sbin/iptables-nft","usr/sbin/ip6tables-nft",
                             "sys/class/net/a22x0"):
                    path=root/link
                    old=path.readlink()
                    path.unlink()
                    path.symlink_to("unexpected")
                    deny()
                    path.unlink()
                    path.symlink_to(old)
                state=root/"var/lib/a22x-sms"
                for name in (state,journal/"inbox.v1"):
                    name.chmod(0o755)
                    deny()
                    name.chmod(0o700)
                for name in (root/"run/a22x-sms-writer.lock",selected/"mm.inbox.native",selected/"mm.data.native"):
                    before=name.read_bytes()
                    mode=name.stat().st_mode&0o777
                    name.chmod(0o666)
                    deny()
                    name.chmod(mode)
                    alias=root/"candidate-alias"
                    name.rename(alias)
                    name.symlink_to(alias)
                    deny()
                    name.unlink()
                    os.link(alias,name)
                    deny()
                    alias.unlink()
                    assert name.read_bytes()==before
                for name in [root/"run/a22x-voice-ctl",root/"run/a22x-voice-tone",selected/"ofono.enabled",selected/"ofono.native",selected/"mm.run",
                             journal/"inbox.v1/pending.inbox",root/"var/lib/a22x-sms/confirming.v1",
                             root/"var/lib/a22x-sms/archive-pending.v1",journal/"pending.empty",root/"usr/share/dbus-1/system.d/a22x-modemd.conf"]:
                    put(name,b"")
                    deny()
                    name.unlink()
                index=selected/"lib/a22x-volte/media-stock.json"
                before=index.read_bytes()
                for bad in [b'{"data_profiles_v1":{},"data_profiles_v1":{}}',
                            b'{"fixture":{},"fixture":{}}',
                            b'{"fixture":[}],"data_profiles_v1":{}}',
                            b'{"data_profiles_v1":{"00101":["none","invalid"]}}']:
                    put(index,bad,0o600)
                    deny()
                put(index,before,0o600)
                providers=root/"usr/share/mobile-broadband-provider-info/serviceproviders.xml"
                providers.chmod(0o666)
                deny()
                providers.chmod(0o644)
                for lane in ("a22x-volte","a22x-volte2"):
                    media=selected/"lib"/lane/"media-stock.json"
                    before=media.read_bytes()
                    media.unlink()
                    deny()
                    put(media,before)
                    deny()
                    put(media,b"",0o600)
                    deny()
                    put(media,before,0o600)
                    alias=root/"profile-alias"
                    os.link(media,alias)
                    deny()
                    media.unlink()
                    media.symlink_to(alias)
                    deny()
                    media.unlink()
                    alias.rename(media)
                for run in ["0","00","1","-1",str(RUN+1),"18446744073709551615","18446744073709551616"]:
                    f.command[-1]=run
                    deny()
                f.command[-1]=str(RUN)
                if masked:
                    mask.unlink()
                    deny()
                    mask.symlink_to("/dev/null")
                f.start()
                assert f.bus.request_name(OF,4)==1
                wait(lambda:f.service.poll() is not None)
                assert f.service.returncode==73
                f.shutdown()
                deny()
                assert f.bus.release_name(OF)==1
            for kind in ("retry","old-exec","wrong-name","foreign-drop","pid",
                         "store-missing","store-load","store-drop","store-active","store-running","store-job",
                         "store-result","store-trigger","store-positive","store-other","store-untested",
                         "store-pid","store-control"):
                with manager(f,kind,activation):
                    deny()
            with manager(f,"ok",activation):
                f.start()
                assert len(snapshot(f)[0])==2
                n.quiet()
                f.shutdown()
            return denied
        finally:
            os.close(reader)


if __name__=="__main__":
    if not __debug__:raise SystemExit(2)
    parser=argparse.ArgumentParser()
    parser.add_argument("--contract",type=Path,required=True)
    args=parser.parse_args()
    assert sha(args.contract)==EXPECTED
    samples=json.loads(args.contract.read_bytes())
    unit=checked_unit(samples)
    results={kind:run(samples[kind],unit,kind=="package") for kind in ["boot","package"]}
    print(json.dumps(dict(program=sha(PROGRAM),qemu=bool(SYSROOT),result="OFFLINE_PASS",
        refused=results,restart_submissions=0,source="D future fixture",physical="NOT_RUN"),sort_keys=True))
