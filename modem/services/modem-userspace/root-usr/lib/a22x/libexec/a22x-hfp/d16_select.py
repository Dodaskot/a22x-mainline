"""Select one explicit mSBC headset in the active user's own PipeWire session.

Only the four graph serials cross the exec boundary. Never open a default
audio device. Refuse mixed or ambiguous pairs and do not request a profile
change or alter desktop policy.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import ctypes
import signal


class NoPair(ValueError):
    pass


def number(value):
    if type(value) is str and value.isascii() and value.isdecimal() and len(value)<=20:
        value=int(value)
    if type(value) is not int or not 0<value<2**64-1:
        raise NoPair('graph identifier')
    return value


def rows_for(rows, type_name):
    return [row for row in rows if row.get('type')=='PipeWire:Interface:'+type_name]


def info(row):
    return row['info']['props']


def port_serial(ports, node, direction):
    chosen=[]
    for p in ports:
        props=info(p)
        if number(props['node.id'])!=node or props.get('port.direction')!=direction:
            continue
        if props.get('port.monitor',False) not in (False,'false') or props.get('port.control',False) not in (False,'false'):
            continue
        if props.get('audio.channel')!='MONO' or props.get('format.dsp')!='32 bit float mono audio':
            raise NoPair('non-mono')
        chosen.append(number(props['object.serial']))
    if len(chosen)!=1:
        raise NoPair('port count')
    return chosen[0]


def pair(rows):
    if type(rows) is not list:
        raise NoPair('invalid graph')
    ports=rows_for(rows,'Port')
    groups={}
    for node in rows_for(rows,'Node'):
        props=info(node)
        kind=props.get('media.class')
        # PipeWire 1.4 / WirePlumber 0.5 publish the HFP SCO source as an internal node behind a virtual
        # bluez_input loopback; that internal node is the headset's own source.
        if kind=='Audio/Source/Internal':
            kind='Audio/Source'
        if kind not in ('Audio/Source','Audio/Sink'):
            continue
        if str(props.get('api.bluez5.codec')).lower()!='msbc':
            continue
        if props.get('api.bluez5.profile') not in ('headset-head-unit','headset-head-unit-msbc'):
            continue
        if props.get('device.api','bluez5')!='bluez5':
            continue
        if number(props.get('audio.channels',1))!=1 or number(props.get('audio.rate',16000))!=16000:
            continue
        if node['info'].get('state')=='error':
            continue
        group=groups.setdefault(number(props['device.id']),{})
        if kind in group:
            raise NoPair('ambiguous nodes')
        group[kind]=node
    if len(groups)!=1:
        raise NoPair('ambiguous headset')
    group=next(iter(groups.values()))
    if set(group)!={'Audio/Source','Audio/Sink'}:
        raise NoPair('incomplete headset')
    src,dst=group['Audio/Source'],group['Audio/Sink']
    sid,did=number(src['id']),number(dst['id'])
    if sid==did:
        raise NoPair('same node')
    # WirePlumber's own loopback (Stream/Input/Audio/Internal of the same bluez device, feeding the virtual
    # bluez_input source) is not another user of the headset; any other link still means busy.
    nodes={number(n['id']):info(n) for n in rows_for(rows,'Node')}
    def own_loopback(peer):
        props=nodes.get(peer,{})
        return (props.get('media.class')=='Stream/Input/Audio/Internal'
                and str(props.get('node.name','')).startswith('bluez_capture_internal.'))
    for link in rows_for(rows,'Link'):
        record=link['info']
        out,inp=number(record['output-node-id']),number(record['input-node-id'])
        if out==sid and own_loopback(inp):
            continue
        if out in (sid,did) or inp in (sid,did):
            raise NoPair('headset busy')
    keys=(number(info(src)['object.serial']),port_serial(ports,sid,'out'),
          number(info(dst)['object.serial']),port_serial(ports,did,'in'))
    if len(set(keys))!=4:
        raise NoPair('serial collision')
    return keys


def graph():
    snapshot=subprocess.run(['/usr/bin/pw-dump'],stdin=subprocess.DEVNULL,
        capture_output=True,timeout=2,check=True)
    return json.loads(snapshot.stdout)


def headset_input(rows):
    """The single WirePlumber virtual headset source (bluez_input.*) present in A2DP mode too."""
    names=[info(n).get('node.name') for n in rows_for(rows,'Node')
           if info(n).get('media.class')=='Audio/Source' and
           str(info(n).get('node.name','')).startswith('bluez_input.')]
    if len(names)!=1 or not isinstance(names[0],str) or not names[0].isprintable():
        raise NoPair('no headset input')
    return names[0]


def hold(name):
    """Capture from the virtual headset source so WirePlumber's own autoswitch selects HFP for the
    call and restores A2DP afterwards. The holder dies with this process image (the bridge)."""
    libc=ctypes.CDLL(None,use_errno=True)
    def child():
        libc.prctl(1,signal.SIGTERM)  # PR_SET_PDEATHSIG
    subprocess.Popen(['/usr/bin/pw-record','--target',name,'--rate','16000','--channels','1',
                      '--media-role','Communication','/dev/null'],
                     stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,
                     close_fds=True,preexec_fn=child)


def main():
    if os.geteuid()==0 or len(sys.argv)!=1:
        return 2
    try:
        # Keep the full graph in this process only. The audio service gets
        # fixed single-byte states, including when a selector fails.
        rows=graph()
        try:
            keys=pair(rows)
        except NoPair:
            hold(headset_input(rows))
            deadline=time.monotonic()+3.0
            while True:
                time.sleep(.2)
                try:
                    keys=pair(graph())
                    break
                except NoPair:
                    if time.monotonic()>deadline:
                        raise
        binary=Path(__file__).resolve().with_name('a22x-hfp-bridge')
        os.execv(binary,[str(binary),*(str(n) for n in keys)])
    except (OSError,ValueError,TypeError,KeyError,AttributeError,subprocess.SubprocessError):
        return 1


if __name__=='__main__':
    sys.exit(main())
