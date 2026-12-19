#!/usr/bin/env python3
"""A22x modem service: presents the modem to the desktop through the ModemManager D-Bus API.

Phosh enables its "Cellular" tile when a modem object exists; NetworkManager turns the tile's switch into
Modem.Enable(). The state comes from the kernel module (debugfs a22x_sms/state). Nothing identifying is published:
the IMEI, IMSI, ICCID and phone number properties stay empty.
"""
import base64
from binascii import unhexlify
import glob
import hashlib
import ipaddress
import stat
import secrets
import json
from dataclasses import dataclass
from functools import lru_cache
import os
import re
import signal
import socket
import subprocess
import sys
import time
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import NamedTuple
from gi.repository import Gio, GLib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import a22x_sms
import a22x_mms

# The staged VoLTE package is under volte/. The installed package is a sibling of a22x-modem/.
module_dir = Path(__file__).resolve().parent
volte_dir = module_dir / 'volte'
sys.path.insert(0, str(volte_dir if volte_dir.is_dir() else module_dir.parent / 'a22x-volte'))
from dialplan import home_plmn as lookup_home_plmn

STATE = '/sys/kernel/debug/a22x_sms/state'
IFACE = 'a22x0'
CALLS = '/sys/kernel/debug/a22x_sms/calls'      # call messages of the modem; takes commands
CALLS1 = '/sys/kernel/debug/a22x_sms/calls1'    # n079+: SIM2's call messages (port 195), read-only
INBOX, READ = Path('/var/lib/a22x-sms/inbox'), Path('/var/lib/a22x-sms/read')
SMS_PART_WAIT = 1800    # s: a long message whose missing parts do not come is shown without them (marked) after this
def _rt(path):
    """V4 single-BOOT: A22X_RUNTIME=/run/a22x relocates /usr/local/lib and /usr/local/libexec (runtime shipped in BOOT).
    Unset: the installed rootfs paths, unchanged."""
    root = os.environ.get('A22X_RUNTIME', '')
    for prefix, sub in (('/usr/local/libexec/', '/libexec/'), ('/usr/local/lib/', '/lib/')):
        if root and path.startswith(prefix):
            return root.rstrip('/') + sub + path[len(prefix):]
    return path


VOICE = _rt('/usr/local/lib/a22x-modem/a22x-voice')


def _notification_command(entry, root, owner=0):
    """Resolve the selected helper once, before entering the bus event loop."""
    legacy = entry.with_name('a22x-notify.py')
    if entry != root / 'lib/a22x-modem/a22x-modemd.py':
        if root in entry.parents:
            return ()
        # Older installations put both scripts in the same directory.
        return (sys.executable, '-I', str(legacy))

    def checked(path, limit, mode):
        st = path.lstat()
        if (not stat.S_ISREG(st.st_mode) or st.st_uid != owner or st.st_nlink != 1
                or stat.S_IMODE(st.st_mode) != mode or not 0 < st.st_size <= limit):
            raise ValueError()
        with path.open('rb') as stream:
            if not os.path.samestat(st, os.fstat(stream.fileno())):
                raise ValueError()
            data = stream.read(limit + 1)
            if len(data) != st.st_size:
                raise ValueError()
            return data

    try:
        raw = checked(root / 'selection.json', 2048, 0o644)
        if checked(root.parent / 'a22x-selector.lock', 64, 0o600) != hashlib.sha256(raw).hexdigest().encode():
            return ()
        receipt = json.loads(raw)
        if (receipt.get('schema') != 'a22x-selection-v1' or receipt.get('state') != 'selected'
                or receipt.get('root') != str(root) or receipt.get('entry') != str(entry)
                or receipt.get('source') not in ('boot', 'package')):
            return ()
        raw = checked(root / 'runtime.json', 32768, 0o644)
        if hashlib.sha256(raw).hexdigest() != receipt['manifest_sha256']:
            return ()
        manifest = json.loads(raw)
        schema = manifest['schema']
        if schema == 'a22x-userspace-v2' and receipt.get('userspace_schema') == schema:
            helper, other, mode = legacy.with_suffix(''), legacy, 0o755
            command = (str(helper),)
        elif schema == 'a22x-userspace-v1' and 'userspace_schema' not in receipt:
            helper, other, mode = legacy, legacy.with_suffix(''), 0o644
            command = (sys.executable, '-I', str(helper))
        else:
            return ()
        if os.path.lexists(other):
            return ()
        record = manifest['files'][str(helper.relative_to(root))]
        program = checked(helper, 4 * 1024 * 1024, mode)
        if record == {'size': len(program), 'sha256': hashlib.sha256(program).hexdigest()}:
            return command
    except (OSError, KeyError, TypeError, ValueError, AttributeError, RecursionError):
        pass
    return ()


NOTIFY_COMMAND = _notification_command(Path(__file__), Path('/run/a22x-selected'))
VOICE_TONE = '/run/a22x-voice-tone'     # "ringback": a22x-voice plays the local ringing tone (older versions ignore it)
BT_STATUS = '/run/a22x-voice-bt-status'
VOICE_CTL = '/run/a22x-voice-ctl'       # the call's output and microphone for a22x-voice ("route=…", "mute=…")
CA = 'org.a22x.CallAudio'               # speaker and microphone of a call, for the user's a22x-callaudio
IMS_SERVICE = _rt('/usr/local/lib/a22x-volte/a22x_ims.py')
IMS2_DIR = _rt('/usr/local/lib/a22x-volte2')     # 1C: the same client parametrized by A22X_IMS_LANE (lane 1 = SIM2, a22x2)
IMS2_CID = 6                                # SIM2's IMS session, as the stock RIL's second-SIM IMS PDN
IMS_QUIT_GRACE, IMS_TERM_GRACE = 65, 12   # seconds for deregistration and final shutdown
VOLTE_CALL = _rt('/usr/local/lib/a22x-volte/volte_call.py')    # recovery of an abandoned IMS registration
VOLTE_SWITCH = '/etc/a22x/volte'                          # "on": dialled calls go over VoLTE first
VOLTE_MARK = '/var/lib/a22x-modem/volte-registered'       # an IMS registration is (or was left) in place
# volte_call.py registers for 7200 s (Expires) and renews the mark then: a registration left by a broken call is gone in
# the network after that, with some margin. Attempts to take it off sooner back off from 1 to 30 minutes.
VOLTE_REG_LIFE, VOLTE_CLEAN_FIRST, VOLTE_CLEAN_MAX = 7200 + 600, 60, 1800
VOLTE_UP = _rt('/usr/local/lib/a22x-volte/ims-up.sh')          # gives the IMS interface its address
VOLTE_ALIAS = '/sys/class/net/a22x1/ifalias'              # the IMS session's addresses, written by the module
RADIO_OFF = '/run/a22x-radio-off'      # exists: airplane mode has switched the modem's radio off
REPORTS = '/sys/kernel/debug/a22x_sms/reports'
SEC = '/sys/kernel/debug/a22x_sms/sec'  # IMS, USSD (0c08) messages of the modem and its verdicts on them
USSD_WAIT = 30                          # seconds the network has to answer a USSD request
# D11: read incoming pages independently of channel programming.
# No built-in country list. A scoped local approval can request one 041a SET.
CB_LOG = '/var/lib/a22x-modem/cell-broadcast.log'
CB_HEADS = '/sys/kernel/debug/a22x_sms/cb_heads'
CB_ROWS = '/sys/kernel/debug/a22x_sms/cb0'
# The SIM's lock as the modem reports it (IPC_SEC_PIN_STATUS): "SIM1 READY|PIN_REQUIRED|PUK_REQUIRED|... events=..."
SIM_STATUS = '/sys/kernel/debug/a22x_ccci_runtime_probe/sim-card-status'
# ModemManager's lock values: none 1, SIM PIN 2, SIM PUK 4
LOCKS = {'PIN_REQUIRED': 2, 'PUK_REQUIRED': 4}
PROVIDERS = '/usr/share/mobile-broadband-provider-info/serviceproviders.xml'
MODE_FILE = Path('/var/lib/a22x-modem/network-mode')    # the user's choice of networks, kept over restarts
# The internet access point: "TYPE APN [USER PASS]" (TYPE ip, ipv6 or ipv4v6; "-" for an empty user or password).
APN_FILE, APN_CTL = '/etc/a22x/apn', '/sys/kernel/debug/a22x_sms/apn'
APN_TYPES = {'ip': 0x02, 'ipv6': 0x05, 'ipv4v6': 0x06}
# Without the file: the access point of the SIM's home network (D5). The home network comes from the IMSI, which the
# modem gives for IPC_MISC_ME_IMSI (0a02 GET, as the stock RIL's IpcTxGetImsi; n063+ passes the answer on in sec).
# Use a generated, local data index from the nine-file package. The override above retains priority.
DATA_PROFILE_FILE = (volte_dir if volte_dir.is_dir() else module_dir.parent / 'a22x-volte') / 'media-stock.json'
APNS_CONF = '/usr/share/mobile-broadband-provider-info/apns-conf.xml'
# ModemManager's mode bits (2G 2, 3G 4, 4G 8, 5G 16) and the modem's IPC_NET_MODE_SEL (0x080a) value for each choice,
# as the stock RIL writes them: 01 GSM only, 0b GSM+WCDMA+LTE, 4b also NR.
MODES = {0x02: 0x01, 0x06: 0x03, 0x0e: 0x0b, 0x1e: 0x4b}
# MMBearerIpFamily. Dual stack is a distinct request, not the mask 1 | 2.
IP4, IP6, IP_DUAL, IP_ANY = 1, 2, 4, 0xffffffff
DATA_LANE = '/sys/kernel/debug/a22x_sms/data_lane'   # n077+: which SIM carries the internet session (module d18)
VOICE_SIM_FILE = '/etc/a22x/voice-sim'  # "2": calls dialled from the desktop go out on SIM2 (CS) while it is registered
DATA_SIM_FILE = '/etc/a22x/data-sim'    # Explicit selection. Failover requires selecting the other SIM.
SWITCH = '/run/a22x-data-off'          # exists: the user switched mobile data off
FIREWALL = _rt('/usr/local/lib/a22x-modem/firewall.sh')
OPERATOR = os.environ.get('A22X_OPERATOR', '')
DNS64_FILE = '/etc/a22x/dns64'
ROOT, MODEM, SIM, BEARER = ('/org/freedesktop/ModemManager1' + x for x in ('', '/Modem/0', '/SIM/0', '/Bearer/0'))
I = 'org.freedesktop.ModemManager1'
LOCKED, DISABLED, SEARCHING, REGISTERED, CONNECTED = 2, 3, 7, 8, 11
# Key tones in an ordinary (CS) call: IPC_CALL_CONT_DTMF (0x0208) SET, data "01 <ASCII tone>" starts a tone and "02 00"
# stops it, byte for byte as the stock RIL builds them (libsec-ril IpcProtocol41Call::IpcTxCallStartContDtmf /
# IpcTxCallStopContDtmf, A226BXXSBDZC3). Each tone sounds DTMF_ON ms, then DTMF_GAP ms of silence before the next.
DTMF_TONES, DTMF_ON, DTMF_GAP = '0123456789*#ABCD', 150, 100
# Key tones in a VoLTE call: the modem sends them as RTP events (the call's media is the modem's). IPC_IMS_DTMF 0x1604 EXEC,
# data [channel 0, event, mode, operation] as libsec-ims OemIPCHandler::ImsHandleDtmf builds it; the event is the RFC 4733
# code (0-9, * 10, # 11, A-D 12-15). Probes in calls the user listened to (D4, 12:53 and 13:29): mode 00 sounds one tone
# per command, whatever the operation byte (2 x start+stop = 4 tones heard); mode 01 sounds none. So one command of
# (mode 00, operation 00) per key, no stop command.
VOLTE_DTMF = (0x00, 0x00)
LTE, NR, EDGE = 1 << 14, 1 << 15, 1 << 4
# SIPC NET registration AcT -> ModemManager access technology.
SIPC_2G = {1: 1 << 1, 2: 1 << 3, 3: EDGE}  # GSM, GPRS, EDGE

XML = {
 I: '''<method name="ScanDevices"/><method name="SetLogging"><arg type="s" direction="in"/></method>
  <property name="Version" type="s" access="read"/>''',
 I + '.Modem': '''<method name="Enable"><arg name="enable" type="b" direction="in"/></method>
  <method name="ListBearers"><arg type="ao" direction="out"/></method>
  <method name="CreateBearer"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
  <method name="DeleteBearer"><arg type="o" direction="in"/></method>
  <method name="SetPowerState"><arg type="u" direction="in"/></method>
  <method name="SetCurrentModes"><arg name="modes" type="(uu)" direction="in"/></method>
  <signal name="StateChanged"><arg type="i"/><arg type="i"/><arg type="u"/></signal>''',
 I + '.Modem.Modem3gpp': '',
 I + '.Modem.Modem3gpp.Ussd': '''<method name="Initiate"><arg name="command" type="s" direction="in"/><arg name="reply" type="s" direction="out"/></method>
  <method name="Respond"><arg name="response" type="s" direction="in"/><arg name="reply" type="s" direction="out"/></method>
  <method name="Cancel"/>''',
 I + '.Modem.Simple': '''<method name="GetStatus"><arg type="a{sv}" direction="out"/></method>
  <method name="Connect"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
  <method name="Disconnect"><arg type="o" direction="in"/></method>''',
 I + '.Bearer': '<method name="Connect"/><method name="Disconnect"/>',
 I + '.Sim': '''<method name="SendPin"><arg name="pin" type="s" direction="in"/></method>
  <method name="SendPuk"><arg name="puk" type="s" direction="in"/><arg name="pin" type="s" direction="in"/></method>
  <method name="EnablePin"><arg name="pin" type="s" direction="in"/><arg name="enabled" type="b" direction="in"/></method>
  <method name="ChangePin"><arg name="old_pin" type="s" direction="in"/><arg name="new_pin" type="s" direction="in"/></method>''',
 I + '.Modem.Voice': '''<method name="ListCalls"><arg type="ao" direction="out"/></method>
  <method name="CreateCall"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
  <method name="DeleteCall"><arg type="o" direction="in"/></method><method name="HangupAll"/>
  <method name="HoldAndAccept"/><method name="HangupAndAccept"/>
  <method name="CallWaitingQuery"><arg type="b" direction="out"/></method>
  <signal name="CallAdded"><arg type="o"/></signal><signal name="CallDeleted"><arg type="o"/></signal>''',
 I + '.Modem.Messaging': '''<method name="List"><arg type="ao" direction="out"/></method>
  <method name="Create"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
  <method name="Delete"><arg type="o" direction="in"/></method>
  <signal name="Added"><arg type="o"/><arg type="b"/></signal><signal name="Deleted"><arg type="o"/></signal>''',
 I + '.Call': '''<method name="Start"/><method name="Accept"/><method name="Hangup"/>
  <method name="A22xSetHeld"><arg type="b" direction="in"/></method>
  <method name="SendDtmf"><arg type="s" direction="in"/></method>
  <signal name="StateChanged"><arg type="i"/><arg type="i"/><arg type="u"/></signal>''',
 I + '.Sms': '<method name="Send"/><method name="Store"><arg type="u" direction="in"/></method>',
}
V = GLib.Variant


def modem_props():
    return {
        'Sim': V('o', SIM), 'SimSlots': V('ao', [SIM]), 'PrimarySimSlot': V('u', 1), 'Bearers': V('ao', []),
        'SupportedCapabilities': V('au', [8]), 'CurrentCapabilities': V('u', 8), 'MaxBearers': V('u', 1),
        'MaxActiveBearers': V('u', 1), 'MaxActiveMultiplexedBearers': V('u', 0), 'Manufacturer': V('s', 'MediaTek'),
        'Model': V('s', 'MT6833'), 'Revision': V('s', ''), 'CarrierConfiguration': V('s', ''),
        'CarrierConfigurationRevision': V('s', ''), 'HardwareRevision': V('s', ''),
        'DeviceIdentifier': V('s', 'a22x-modem'), 'Device': V('s', '/sys/devices/platform/10209000.modem'),
        'Physdev': V('s', '/sys/devices/platform/10209000.modem'), 'Drivers': V('as', ['a22x']), 'Plugin': V('s', 'a22x'),
        'PrimaryPort': V('s', IFACE), 'Ports': V('a(su)', [(IFACE, 2)]), 'EquipmentIdentifier': V('s', ''),
        'UnlockRequired': V('u', 1), 'UnlockRetries': V('a{uu}', {}), 'State': V('i', SEARCHING),
        'StateFailedReason': V('u', 0), 'AccessTechnologies': V('u', 0), 'SignalQuality': V('(ub)', (0, False)),
        'OwnNumbers': V('as', []), 'PowerState': V('u', 3), 'SupportedModes': V('a(uu)', [(m, 0) for m in sorted(MODES)]),
        'CurrentModes': V('(uu)', (0x1e, 0)), 'SupportedBands': V('au', []), 'CurrentBands': V('au', []),
        'SupportedIpFamilies': V('u', IP4 | IP6 | IP_DUAL),
    }


PROPS = {
    ROOT: {I: {'Version': V('s', '1.24.0')}},
    MODEM: {
        I + '.Modem': modem_props(),
        I + '.Modem.Modem3gpp': {
            'Imei': V('s', ''), 'RegistrationState': V('u', 2), 'OperatorCode': V('s', ''), 'OperatorName': V('s', ''),
            'EnabledFacilityLocks': V('u', 0), 'SubscriptionState': V('u', 0), 'EpsUeModeOperation': V('u', 0),
            'Pco': V('a(ubay)', []), 'InitialEpsBearer': V('o', '/'), 'InitialEpsBearerSettings': V('a{sv}', {}),
            'PacketServiceState': V('u', 0)},
        # USSD (n059+ passes the modem's 0c08 messages on, in a22x_sms/sec): State 1 idle, 2 active, 3 waits for the user
        I + '.Modem.Modem3gpp.Ussd': {'State': V('u', 1), 'NetworkNotification': V('s', ''), 'NetworkRequest': V('s', '')},
        I + '.Modem.Simple': {},
        I + '.Modem.Voice': {'Calls': V('ao', []), 'EmergencyOnly': V('b', False),
                             'A22xCallManagement': V('b', False)},
        I + '.Modem.Messaging': {'Messages': V('ao', []), 'SupportedStorages': V('au', [2]), 'DefaultStorage': V('u', 2)},
    },
    SIM: {I + '.Sim': {
        'Active': V('b', True), 'SimIdentifier': V('s', ''), 'Imsi': V('s', ''), 'Eid': V('s', ''),
        'OperatorIdentifier': V('s', ''), 'OperatorName': V('s', ''), 'EmergencyNumbers': V('as', ['112']),
        'PreferredNetworks': V('a(su)', []), 'Gid1': V('ay', b''), 'Gid2': V('ay', b''), 'SimType': V('u', 1),
        'EsimStatus': V('u', 0), 'Removability': V('u', 1)}},
    BEARER: {I + '.Bearer': {
        'Interface': V('s', ''), 'Connected': V('b', False), 'ConnectionError': V('(ss)', ('', '')),
        'Suspended': V('b', False), 'Multiplexed': V('b', False), 'Ip4Config': V('a{sv}', {'method': V('u', 0)}),
        'Ip6Config': V('a{sv}', {'method': V('u', 0)}), 'Stats': V('a{sv}', {}), 'ReloadStatsSupported': V('b', False),
        'IpTimeout': V('u', 20), 'BearerType': V('u', 1), 'ProfileId': V('i', -1), 'Properties': V('a{sv}', {})}},
}
for k, v in PROPS[MODEM].items():
    XML[k] += ''.join('<property name="%s" type="%s" access="read"/>' % (n, x.get_type_string()) for n, x in v.items())
CALL_PROPS = {'State': V('i', 0), 'StateReason': V('i', 0), 'Direction': V('i', 1), 'Number': V('s', ''),
              'A22xCanHold': V('b', False),
              'Multiparty': V('b', False), 'AudioPort': V('s', ''), 'AudioFormat': V('a{sv}', {})}
SMS_PROPS = {'State': V('u', 3), 'PduType': V('u', 1), 'Number': V('s', ''), 'Text': V('s', ''), 'Data': V('ay', b''),
             'SMSC': V('s', ''), 'Validity': V('(uv)', (0, V('u', 0))), 'Class': V('i', -1), 'TeleserviceId': V('u', 0),
             'ServiceCategory': V('u', 0), 'DeliveryReportRequest': V('b', False), 'MessageReference': V('u', 0),
             'Timestamp': V('s', ''), 'DischargeTimestamp': V('s', ''), 'DeliveryState': V('u', 0x100), 'Storage': V('u', 2)}
for i, props in ((I + '.Call', CALL_PROPS), (I + '.Sms', SMS_PROPS)):
    XML[i] += ''.join('<property name="%s" type="%s" access="read"/>' % (n, x.get_type_string()) for n, x in props.items())
XML[I + '.Bearer'] += ''.join('<property name="%s" type="%s" access="read"/>' % (n, x.get_type_string())
                              for n, x in PROPS[BEARER][I + '.Bearer'].items())
XML[I + '.Sim'] += ''.join('<property name="%s" type="%s" access="read"/>' % (n, x.get_type_string())
                           for n, x in PROPS[SIM][I + '.Sim'].items())
XML[CA] = ('<method name="SetBluetooth"><arg name="on" type="b" direction="in"/><arg type="b" direction="out"/></method>'
           '<property name="BluetoothRequested" type="b" access="read"/><property name="BluetoothActive" type="b" access="read"/>'
           '<property name="BluetoothBlocked" type="b" access="read"/>'
           '<method name="SetSpeaker"><arg name="on" type="b" direction="in"/><arg type="b" direction="out"/></method>'
           '<method name="SetMute"><arg name="mute" type="b" direction="in"/><arg type="b" direction="out"/></method>'
           '<property name="Speaker" type="b" access="read"/><property name="Mute" type="b" access="read"/>')
PROPS[ROOT][CA] = {'Speaker': V('b', False), 'Mute': V('b', False),
                   'BluetoothRequested': V('b', False), 'BluetoothActive': V('b', False),
                   'BluetoothBlocked': V('b', False)}
OM = '''<method name="GetManagedObjects"><arg type="a{oa{sa{sv}}}" direction="out"/></method>
 <signal name="InterfacesAdded"><arg type="o"/><arg type="a{sa{sv}}"/></signal>
 <signal name="InterfacesRemoved"><arg type="o"/><arg type="as"/></signal>'''


def info(name, body):
    return Gio.DBusNodeInfo.new_for_xml('<node><interface name="%s">%s</interface></node>' % (name, body)).interfaces[0]


def _read_text(path):
    with open(path) as src:
        return src.read()


def _new_events(path, seen, *, calls=False, boundary=False):
    """Read each seq_file afresh. Only decode complete entries beyond the cursor."""
    with open(path, 'rb', buffering=0) as f:
        lines = f.read().decode('ascii', errors='replace').split('\n')
    # Both seq_file formatters terminate every published record with LF.
    tail = lines.pop()  # empty after LF, otherwise a partial last record
    events = []
    for row in map(str.split, lines):
        # The driver prints a decimal u32. Discard invalid rows before advancing.
        if not row or len(row[0]) > 10 or not row[0].isdigit():
            continue
        seq = int(row[0])
        if not seen < seq <= 0xffffffff:
            continue
        # The second field is the low u32 of monotonic milliseconds.
        if len(row) < 2 or len(row[1]) > 10 or not row[1].isdigit() or int(row[1]) > 0xffffffff:
            continue
        try:
            if calls:
                if len(row) != 3:
                    continue
                data = unhexlify(row[2])
                if len(data) < 3:
                    continue
            else:
                if len(row) not in (4, 5):
                    continue
                data = unhexlify(row[4]) if len(row) == 5 else b''
                # USSD indications need the whole declared body. Padding is legal.
                if row[3] == '0c08/3' and (len(data) < 3 or data[2] > len(data) - 3):
                    continue
        except ValueError:
            continue
        events.append((seq, row, data))
        seen = seq
    # Polling can retain good neighbours. A request needs a trustworthy last row.
    if boundary and (tail or (lines and (not events or events[-1][1] != lines[-1].split()))):
        raise OSError('incomplete SEC boundary')
    return events


def airplane():
    """Every radio with a kill switch (Wi-Fi, Bluetooth) is blocked."""
    blocked = []
    for r in glob.glob('/sys/class/rfkill/rfkill*'):
        try:
            if _read_text(r + '/type').strip() in ('wlan', 'bluetooth'):
                blocked.append(_read_text(r + '/soft').strip() == '1')
        except OSError:
            pass
    return bool(blocked) and all(blocked)


_names = {}


def operator(plmn):
    """The network's name from the operator database, else its code."""
    if plmn not in _names:
        _names[plmn] = plmn
        try:
            # Brands that use an operator's network list only its code; the operator itself usually has several.
            found = [(len(list(prov.iter('network-id'))), prov.findtext('name')) for prov in ET.parse(PROVIDERS).getroot().iter('provider')
                     if any(n.get('mcc') + n.get('mnc') == plmn for n in prov.iter('network-id'))]
            if found:
                _names[plmn] = max(found, key=lambda f: f[0])[1] or plmn
        except Exception:
            pass
    return _names[plmn]


def dns64_resolvers():
    """Optional operator-compatible fallback for IPv6-only sessions without DNS in the bearer."""
    try:
        fd = os.open(DNS64_FILE, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
        try:
            if not stat.S_ISREG(os.fstat(fd).st_mode):
                return ()
            data = os.read(fd, 257)
        finally:
            os.close(fd)
        if not re.fullmatch(rb'(?:[0-9A-Fa-f:]{2,39}\r?\n)?[0-9A-Fa-f:]{2,39}(?:\r?\n)?', data):
            return ()
        servers = tuple(ipaddress.IPv6Address(line.decode('ascii')) for line in data.splitlines())
        if len(set(servers)) != len(servers) or any(
                a.is_unspecified or a.is_loopback or a.is_multicast or a.is_link_local
                or a.ipv4_mapped is not None for a in servers):
            return ()
        return tuple(map(str, servers))
    except (OSError, ValueError):
        return ()


def _v4_epoch():
    """Recognize only n063's fast IPv4 path with old RS and RA timestamps."""
    try:
        row = _read_text(STATE)
        pairs = [w.split('=', 1) for w in row.split()]
        state = dict(pairs)
        if not row.endswith('\n') or len(pairs) != len(state):
            return None
        if [state[k] for k in ('pdn', 'stop', 'error', 'blocked')] != ['5', '0', '0', '0']:
            return None
        fields = 't_first t_def t_act t_cfg t_rs t_ra t_up'.split()
        epoch = tuple(int(state[k]) for k in fields if state[k].isascii() and state[k].isdecimal())
        first, define, act, cfg, rs, ra, up = epoch
        if (0 < min(rs, ra) <= max(rs, ra) < define < act < cfg < up < cfg + 8000 and
                0 < first and first + up + 2 < time.monotonic_ns() // 1000000 < 2**32):
            return epoch
    except (OSError, KeyError, ValueError):
        pass
    return None


def session_addresses(alias=None):
    """The internet session's addresses from the module's interface alias: the global IPv6 address (None when the
    session has no IPv6) and the IPv4 part {'address', 'dns'} (None without IPv4, n059+)."""
    epoch = _v4_epoch() if alias is None else None
    try:
        words = (_read_text('/sys/class/net/%s/ifalias' % IFACE) if alias is None else alias).split()
    except OSError:
        return None, None
    v6 = words[1] if len(words) >= 2 and words[1] not in ('::', '') else None
    kv = dict(w.split('=', 1) for w in words[2:] if '=' in w)
    v4 = None
    if kv.get('v4', '0.0.0.0') != '0.0.0.0':
        v4 = {'address': kv['v4'], 'dns': [d for d in kv.get('dns4', '').split(',') if d and d != '0.0.0.0']}
    if (epoch is not None and v4 and v6 and len(words) == 4 and words[2].startswith('v4=') and
            words[3].startswith('dns4=') and _v4_epoch() == epoch):
        v6 = None
    return v6, v4


def select_family(path, requested):
    """Keep the original address pair for PDN loss monitoring. Only expose the requested family."""
    session = session_addresses()
    v6, v4 = session
    if not v6 and not v4:
        raise DataSimRefused('no addresses')
    family = IP_DUAL if v4 and v6 else IP4 if v4 else IP6
    props = PROPS[path][I + '.Bearer']
    if props['Connected'].unpack():
        existing = props['Properties'].unpack().get('ip-type')
        if existing not in (IP4, IP6, IP_DUAL) or requested not in (0, IP_ANY, existing):
            raise DataSimRefused('another family is already active')
        requested = existing
    if requested not in (0, IP_ANY):
        if family != IP_DUAL and requested != family:
            raise DataSimRefused('requested family unavailable on this session')
        family = requested
    return session, family


def bearer_config(v6, v4, dns6, family):
    """A bearer's data port and static IP settings for the session's addresses (shared by both SIMs' bearers)."""
    if family == IP4:
        v6 = None
    elif family == IP6:
        v4 = None
    none = V('a{sv}', {'method': V('u', 0)})
    return dict(Interface=V('s', IFACE), Properties=V('a{sv}', {'ip-type': V('u', family)}),
        Ip6Config=V('a{sv}', dict({
        'method': V('u', 2), 'address': V('s', v6), 'prefix': V('u', 64), 'gateway': V('s', 'fe80::1'),
        'mtu': V('u', 1400)}, **dns6)) if v6 else none,
        Ip4Config=V('a{sv}', dict({'method': V('u', 2), 'address': V('s', v4['address']), 'prefix': V('u', 32),
                                   'mtu': V('u', 1400)}, **{'dns%d' % (k + 1): V('s', d) for k, d in enumerate(v4['dns'])}))
        if v4 else none)


def home_plmn(imsi):
    return lookup_home_plmn(imsi, PROVIDERS, APNS_CONF)


def imsi_answer(data):
    """The IMSI in the modem's 0a02 answer (IpcProtocol41Misc::IpcRxMiscImsi: length, then ASCII digits)."""
    if len(data) < 2 or not 6 <= data[0] <= 15 or len(data) < 1 + data[0]:
        return None
    s = data[1:1 + data[0]].decode('ascii', 'replace')
    return s if s.isdigit() else None


PDP = {'ip': 'ip', 'ipv4': 'ip', 'ipv6': 'ipv6', 'ipv4v6': 'ipv4v6'}
HPLMN = re.compile('[0-9]{5,6}')
LABEL = re.compile('[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?')


def valid_apn(name):
    return (isinstance(name, str) and 1 <= len(name) <= 99 and
            all(LABEL.fullmatch(s) for s in name.split('.')))


@dataclass(frozen=True)
class Row:
    apn: str
    protocol: str
    usable: bool
    authenticated: bool
    inferred: bool


def internet_row(a):
    """Return no row for a different service. Keep ambiguous rows visible to the decision."""
    flags = {s.strip().lower() for s in (a.get('type') or '*').split(',')}
    enabled = a.get('carrier_enabled', 'true').lower()
    if not flags.intersection(('default', '*')) or enabled in ('false', '0'):
        return None
    name = a.get('apn', '').lower()
    protocol = PDP.get((a.get('protocol') or 'ipv4v6').lower(), '')
    roaming = PDP.get((a.get('roaming_protocol') or protocol).lower(), '')
    auth = bool(a.get('user') or a.get('password') or a.get('auth') or
                a.get('authtype', '') not in ('', '-1', '0'))
    eligible = (enabled in ('true', '1') and valid_apn(name) and bool(protocol)
                and roaming == protocol and not any(a.get(k) for k in
                    ('mvno_type', 'mvno_match_data', 'proxy', 'port', 'roaming', 'databearer'))
                and all(a.get(k, '') in ('', '0') for k in
                    ('bearer', 'bearer_bitmask', 'network_type_bitmask', 'profile_id'))
                and all(a.get(k, '') in ('', '-1') for k in ('carrier_id', 'apn_set_id')))
    return Row(name if eligible else '', protocol, eligible, auth, not a.get('protocol'))


def _profile_pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate profile key')
        result[key] = value
    return result


@lru_cache(maxsize=1)
def _data_profiles(path):
    """Read the immutable profile once per service generation. Missing and corrupt differ."""
    try:
        with open(path, 'rb') as src:
            raw = src.read((4 << 20) + 1)
        if not raw or len(raw) > (4 << 20):
            return None
        tree = json.loads(raw, object_pairs_hook=_profile_pairs)
        if not isinstance(tree, dict):
            return None
        data = tree.get('data_profiles_v1', {})
        if not isinstance(data, dict):
            return None
        for home, value in data.items():
            if not HPLMN.fullmatch(home):
                return None
            if value is not None and not (
                    isinstance(value, list) and len(value) == 2 and
                    isinstance(value[0], str) and value[0] in APN_TYPES and valid_apn(value[1])):
                return None
        return data
    except FileNotFoundError:
        # Legacy package with no generated data. Only an unambiguous local XML selection is possible.
        return {}
    except (OSError, ValueError, RecursionError):
        return None


def _local_apn(plmn):
    """Legacy or new HPLMN. Never resolve a tie by order, a name heuristic or the visited network."""
    try:
        with open(APNS_CONF, 'rb') as src:
            raw = src.read((4 << 20) + 1)
        if len(raw) > (4 << 20) or b'<!DOCTYPE' in raw.upper() or b'<!ENTITY' in raw.upper():
            return None
        root = ET.fromstring(raw)
        if root.tag != 'apns':
            return None
        found = set()
        for node in root:
            a = node.attrib
            if node.tag != 'apn':
                return None
            if a.get('mcc') != plmn[:3] or a.get('mnc') != plmn[3:]:
                continue
            row = internet_row(a)
            if row is None:
                continue
            if not row.usable or a.get('auth') or a.get('authtype', '') not in ('', '-1', '0'):
                return None
            user, password = a.get('user', ''), a.get('password', '')
            if (user or password) and a.get('authtype') == '0':
                return None
            if any(not re.fullmatch(r'[!-~]{0,99}', field) or field in ('-', 'reopen')
                   for field in (user, password)):
                return None
            found.add((APN_TYPES[row.protocol], row.apn, user, password))
            if len(found) > 1:
                return None
        return next(iter(found), None)
    except (OSError, ValueError, LookupError, ET.ParseError):
        return None


def apn_auto(plmn):
    """Only indexed, unambiguous home-network profiles may select an Internet APN."""
    if not isinstance(plmn, str) or not HPLMN.fullmatch(plmn):
        return None
    profiles = _data_profiles(DATA_PROFILE_FILE)
    if profiles is None:
        return None
    if plmn not in profiles:
        return _local_apn(plmn)
    row = profiles[plmn]
    if row is None:
        return None
    return APN_TYPES[row[0]], row[1].lower(), '', ''


def apn_wanted(home=None):
    """The access point as (type byte, apn, user, password), or None: /etc/a22x/apn when it exists, else the one of
    the SIM's home network (D5)."""
    try:
        w = _read_text(APN_FILE).split()
    except OSError:
        return apn_auto(home)
    if len(w) not in (2, 4) or w[0] not in APN_TYPES:
        return None
    user, pw = (w[2], w[3]) if len(w) == 4 else ('-', '-')
    return APN_TYPES[w[0]], w[1], '' if user == '-' else user, '' if pw == '-' else pw


def _initial_name(home, data_name):
    """Match an optional local attach choice to the SIM's home network and current data APN."""
    path = Path(APN_FILE).with_name('initial-apns.json')
    try:
        # A missing optional file is distinct from a broken link or an unreadable policy.
        try:
            fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
        except FileNotFoundError:
            return data_name
        with os.fdopen(fd, 'rb') as src:
            if not stat.S_ISREG(os.fstat(src.fileno()).st_mode):
                return None
            raw = src.read(65537)
        if not raw or len(raw) > 65536:
            return None
        obj = json.loads(raw, object_pairs_hook=_profile_pairs)
        if not isinstance(obj, dict) or set(obj) != {'initial_profiles_v1'}:
            return None
        pairs = obj['initial_profiles_v1']
        if not isinstance(pairs, dict):
            return None
        for key, pair in pairs.items():
            if (not HPLMN.fullmatch(key) or not isinstance(pair, list) or len(pair) != 2 or
                    not all(valid_apn(name) for name in pair) or pair[0].lower() == pair[1].lower()):
                return None
        if home not in pairs:
            return data_name
        source, target = (item.lower() for item in pairs[home])
        if source != data_name:
            return None
        return _initial_from_catalogue(APNS_CONF, home, target)
    except (OSError, ValueError, RecursionError):
        return None


@lru_cache(maxsize=8)
def _initial_from_catalogue(path, home, name):
    """Only allow an owner selection backed by an anonymous default + SUPL row."""
    try:
        with open(path, 'rb') as src:
            raw = src.read((4 << 20) + 1)
        if len(raw) > (4 << 20) or b'<!DOCTYPE' in raw.upper() or b'<!ENTITY' in raw.upper():
            return None
        root = ET.fromstring(raw)
        if root.tag != 'apns':
            return None
        found = False
        for node in root:
            if node.tag != 'apn':
                return None
            a = node.attrib
            if (a.get('mcc') != home[:3] or a.get('mnc') != home[3:] or
                    a.get('apn', '').lower() != name):
                continue
            flags = [s.strip().lower() for s in a.get('type', '').split(',')]
            row = internet_row(a)
            if (len(flags) != 2 or set(flags) != {'default', 'supl'} or
                    set(a) - {'carrier', 'apn', 'mcc', 'mnc', 'type', 'protocol', 'carrier_enabled'} or
                    row is None or not row.usable or row.authenticated or row.protocol != 'ipv4v6'):
                return None
            found = True
        return name if found else None
    except (OSError, ValueError, LookupError, ET.ParseError):
        return None


def initial_profile(home, wanted):
    """Only indexed, unambiguous dual-stack data profiles without credentials or an override."""
    if not isinstance(home, str) or not HPLMN.fullmatch(home) or os.path.lexists(APN_FILE):
        return None
    profiles = _data_profiles(DATA_PROFILE_FILE)
    entry = profiles.get(home) if profiles else None
    if not entry or entry[0] != 'ipv4v6' or not valid_apn(entry[1]):
        return None
    name = entry[1].lower()
    if wanted != (APN_TYPES['ipv4v6'], name, '', ''):
        return None
    name = _initial_name(home, name)
    if name is None:
        return None
    # IPC_GPRS_SYNC_PROFILE_INFO. Single default + SUPL profile, IPv4v6 at home,
    # IPv4 for roaming, DataAuth.NONE. Never copy credentials from the prior card.
    buf = bytearray(320)
    buf[:2] = b'\x01\x01'
    buf[4:4 + len(name)] = name.encode('ascii')
    buf[105:109] = (17 | 4).to_bytes(4, 'little')
    buf[109:111] = bytes((6, 2))
    return bytes(buf)


def ussd_text(dcs, data):
    """The text of a USSD string by its data coding scheme (3GPP 23.038, CBS groups): GSM 7-bit or UCS-2."""
    group, alphabet = dcs >> 4, 0
    if group == 1 and dcs & 15 == 1:
        return data[2:].decode('utf-16-be', 'replace')         # UCS-2 after a 2-byte language
    if group in (4, 5, 6, 7) or group == 9:
        alphabet = (dcs >> 2) & 3
    if alphabet == 2:
        return data.decode('utf-16-be', 'replace')
    if alphabet == 1:
        return data.decode('latin-1')
    n = len(data) * 8 // 7
    v = a22x_sms.septets(data, n)
    if v and v[-1] in (0, 13) and len(data) * 8 % 7 == 0:
        v = v[:-1]                                              # the CR (or zero) that fills 7 spare bits
    return a22x_sms.gsm(v)


class CBContext(NamedTuple):
    home: str
    serving: str
    roaming: bool
    first_ms: int
    sim_events: int


class CBOffer(NamedTuple):
    context: CBContext
    issued_ns: int
    expires_ns: int
    ranges: tuple


def _cb_pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError('duplicate CB field')
        result[key] = value
    return result


def _cb_net(value):
    return type(value) is str and bool(re.fullmatch('[0-9]{5,6}', value))


def _cb_number(n, bits=64):
    return type(n) is int and 0 < n < (1 << bits) - 1


def cb_context(home, status, state, reports):
    """Existing local observations can veto an approval. They cannot choose ranges."""
    if not _cb_net(home) or not all(type(v) is str and v.endswith('\n') for v in (status, state, reports)):
        return None
    sim = [l.split() for l in status.splitlines() if l.split()[:1] == ['SIM1']]
    if len(sim) != 1 or len(sim[0]) != 5 or sim[0][1] != 'READY':
        return None
    if not (re.fullmatch(r'events=[1-9][0-9]{0,9}', sim[0][2]) and
            re.fullmatch(r'latest=(?:READY|INIT_COMPLETE|PB_INIT_COMPLETE)', sim[0][3]) and
            re.fullmatch(r'query=[A-Z_]+', sim[0][4])):
        return None
    events = int(sim[0][2][7:])
    keys = ('stop', 'blocked', 'finished', 'error', 'registered', 'domain', 'state', 't_first')
    fields = {}
    for word in state.split():
        name, _, raw = word.partition('=')
        if name in keys:
            if name in fields or not re.fullmatch('[0-9]{1,10}', raw):
                return None
            fields[name] = int(raw)
    if len(fields) != len(keys) or any(fields[k] for k in keys[:4]):
        return None
    if not (_cb_number(events, 32) and _cb_number(fields['t_first'], 32) and
            fields['domain'] in (2, 3) and fields['state'] in (2, 6) and
            fields['registered'] in (4, 8, 12) and fields['registered'] & (1 << fields['domain'])):
        return None
    # Reject a retained mixture, a partial value, or a longer number sharing a prefix.
    seen = re.findall(r'"PLMN"\s*:\s*"([0-9]{5,6})"', reports)
    if len(seen) != reports.count('"PLMN"') or len(set(seen)) != 1:
        return None
    return CBContext(home, seen[0], fields['state'] == 6, fields['t_first'], events)


def _cb_key(row):
    if type(row) is not dict or not all(_cb_net(row.get(k)) for k in ('home', 'serving')):
        raise ValueError('CB scope')
    if type(row.get('roaming')) is not bool:
        raise ValueError('CB roaming')
    return row['home'], row['serving'], row['roaming']


def _cb_ranges(items):
    # Seven is the maximum evidenced for this implementation, not a radio limit.
    if type(items) is not list or not 1 <= len(items) <= 7:
        raise ValueError('CB range count')
    result = []
    for pair in items:
        if (type(pair) is not list or len(pair) != 2 or any(type(n) is not int for n in pair)
                or not 0 <= pair[0] <= pair[1] <= 65535 or result and pair[0] <= result[-1][1]):
            raise ValueError('CB interval')
        result.append(tuple(pair))
    return tuple(result)


def cb_select(raw, context, invocation, now_ns):
    """One explicit, unexpired local approval. No country, MCC, prefix or global fallback."""
    if (type(raw) is not bytes or not 0 < len(raw) <= 16384 or type(context) is not CBContext or
            not _cb_number(now_ns) or type(invocation) is not str or
            not re.fullmatch('[0-9a-f]{32}', invocation) or not _cb_number(context.first_ms, 32)
            or not _cb_number(context.sim_events, 32) or type(context.roaming) is not bool):
        return None
    try:
        doc = json.loads(raw.decode('ascii'), object_pairs_hook=_cb_pairs)
        if type(doc) is not dict or set(doc) != {
                'version', 'slot', 'invocation', 'first_ms', 'sim_events', 'issued_ns', 'expires_ns',
                'home', 'serving', 'roaming', 'rules'}:
            return None
        if not (type(doc['version']) is int and doc['version'] == 1 and
                type(doc['slot']) is int and doc['slot'] == 1 and doc['invocation'] == invocation and
                _cb_number(doc['first_ms'], 32) and _cb_number(doc['sim_events'], 32) and
                doc['first_ms'] == context.first_ms and doc['sim_events'] == context.sim_events and
                _cb_number(doc['issued_ns']) and _cb_number(doc['expires_ns']) and
                doc['issued_ns'] <= now_ns < doc['expires_ns'] and
                _cb_key(doc) == context[:3] and type(doc['rules']) is list and doc['rules']):
            return None
        rules = {}
        for row in doc['rules']:
            key = _cb_key(row)
            if set(row) != {'home', 'serving', 'roaming', 'ranges'} or key in rules:
                return None
            rules[key] = _cb_ranges(row['ranges'])
        if context[:3] in rules:
            return CBOffer(context, doc['issued_ns'], doc['expires_ns'], rules[context[:3]])
    except (ValueError, RecursionError):
        pass
    return None


# Deliberately separate from APN, SMS, device identifiers, and packaged defaults.
CB_PROFILE_MODE = os.environ.get('A22X_CB_PROFILE')
CB_PROFILE_FILE = '/run/a22x-cb-profile-v1.json'


def _cb_document():
    """Read an atomically published local document without following links."""
    try:
        fd = os.open(CB_PROFILE_FILE, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC)
        try:
            before = os.fstat(fd)
            if (not stat.S_ISREG(before.st_mode) or before.st_uid != 0 or before.st_nlink != 1
                    or stat.S_IMODE(before.st_mode) not in (0o400, 0o600) or not 1 <= before.st_size <= 16384):
                return None
            raw = os.read(fd, 16385)
            after = os.fstat(fd)
            if (len(raw) != before.st_size or before.st_ctime_ns != after.st_ctime_ns or
                    before.st_mtime_ns != after.st_mtime_ns or before.st_size != after.st_size or
                    not os.path.samestat(after, os.stat(CB_PROFILE_FILE, follow_symlinks=False))):
                return None
            return raw
        finally:
            os.close(fd)
    except OSError:
        return None


def cb_text(dcs, content):
    """The text of a cell broadcast page by its data coding scheme (3GPP 23.038 section 5)."""
    g = dcs >> 4
    if g == 1 and dcs & 15 == 1:
        return content[2:].decode('utf-16-be', 'replace')       # UCS-2 after a 2-byte language
    ucs2 = (g in (4, 5, 6, 7) and (dcs >> 2) & 3 == 2) or g == 9 and (dcs >> 2) & 3 == 2
    if ucs2:
        return content.decode('utf-16-be', 'replace')
    v = a22x_sms.septets(content, len(content) * 8 // 7)
    t = a22x_sms.gsm(v)
    if g == 1 and dcs & 15 == 0:
        t = t[3:]                                               # the 2-letter language and CR in front
    return t


def cb_page_parse(data):
    """(serial, message id, page, pages, text) of one GSM-format page (88 bytes: serial 2, message id 2, DCS,
    page parameter, 82 bytes of content), or None."""
    if len(data) < 90 or data[1] != 88:
        return None
    page = data[2:90]
    serial, mid, dcs, pp = page[0] << 8 | page[1], page[2] << 8 | page[3], page[4], page[5]
    n, total = pp >> 4, pp & 15
    if not n and not total:
        n = total = 1
    elif not n or n > total:
        return None
    # the rest of a page is filled with CR (GSM 7-bit: also '@' for zero bits) or zero bytes (UCS-2)
    text = cb_text(dcs, page[6:]).rstrip('\x00\r\n').rstrip('@').rstrip('\x00\r\n')
    return serial, mid, n, total, text


def ussd_frame(kind, text=''):
    """IPC_SS_USSD (0c08) EXEC data as the stock RIL builds it (IpcTxSsSendUssd/CancelUssd): kind 1 request, 2 answer,
    3 cancel; DCS 0x0F, length, packed GSM 7-bit text; 185 bytes."""
    if kind == 3:
        return bytes([3]) + bytes(184)
    v = a22x_sms.to7(text)
    if v is None or not v or len(v) > 182:
        raise ValueError('USSD text must be GSM 7-bit, 1 to 182 characters')
    packed = a22x_sms.pack7(v)
    return (bytes([kind, 0x0F, len(packed)]) + packed).ljust(185, b'\0')


def quality(reg, s):
    """Percent from the LTE (or NR) reference signal: -120 dBm is 0, -80 dBm is 100."""
    if 'rsrp' not in s:
        return (60 if reg else 0, False)      # this module does not report the strength
    v = max([x for x in (s['rsrp'], s.get('nr_rsrp', 0)) if x < 0], default=0)
    if reg and not v:
        # registered without an LTE/NR level (2G/3G: the module reports only LTE's): a fair middle, not "no signal"
        return (50, False)
    return (max(0, min(100, (v + 120) * 100 // 40)) if reg and v else 0, True)


# D17. A second *logical* modem, strictly observation only. Neither route
# delegates to the primary command path, even if a client guesses a method.
MODEM2, SIM2 = ROOT + '/Modem/1', ROOT + '/SIM/1'
SIM2_STATE = '/sys/kernel/debug/a22x_sms/sim2'
MM_MODEM, MM_3GPP, MM_SIM = I + '.Modem', I + '.Modem.Modem3gpp', I + '.Sim'


def simple_status(interfaces):
    """MM Simple encodes the signed Modem.State property as a uint32.

    libmm-glib reads exactly that variant type. A bearer on the other
    logical modem must never supply this object's network information.
    """
    modem = interfaces[MM_MODEM]
    state = modem['State'].unpack()
    result = {'state': V('u', state & 0xffffffff)}
    if state >= REGISTERED:
        result['signal-quality'] = modem['SignalQuality']
        result['access-technologies'] = modem['AccessTechnologies']
        if modem['CurrentBands'].n_children():
            result['current-bands'] = modem['CurrentBands']
        network = interfaces.get(MM_3GPP, {})
        for source, key in (('RegistrationState', 'm3gpp-registration-state'),
                            ('OperatorCode', 'm3gpp-operator-code'),
                            ('OperatorName', 'm3gpp-operator-name')):
            value = network.get(source)
            if value is not None and (source == 'RegistrationState' or value.unpack()):
                result[key] = value
    return V('(a{sv})', (result,))


DBUS_OM = 'org.freedesktop.DBus.ObjectManager'
DBUS_PROPS = 'org.freedesktop.DBus.Properties'


class Slot2Sample(NamedTuple):
    epoch: int
    events: int
    status: str
    cs: int = -1
    ps: int = -1
    cs_act: int = -1
    ps_act: int = -1


_CARD_LABELS = frozenset(('NO_REPORT', 'READY', 'SIM_LOCK_REQUIRED', 'INSIDE_PF_ERROR',
                          'LOCK_SC', 'LOCK_FD', 'LOCK_PN', 'LOCK_PU', 'LOCK_PP', 'LOCK_PC',
                          'PIN_REQUIRED', 'PUK_REQUIRED', 'CARD_BLOCKED', 'CARD_NOT_PRESENT', 'CARD_ERROR'))
_INIT_LABELS = ('INIT_COMPLETE', 'PB_INIT_COMPLETE')
_CARD_ROW = re.compile(r'SIM([12]) ([A-Z_]{1,24}) events=(0|[1-9][0-9]{0,9}) latest=([A-Z_]{1,24}) query=([A-Z_]{1,24})\n')
_SLOT2_V1 = re.compile(r'version=1 epoch=(0|[1-9][0-9]{0,19}) events=(0|[1-9][0-9]{0,19}) status=([A-Z_]{1,24})'
                      + ''.join(' ' + key + r'=(-1|0|[1-9][0-9]{0,2})' for key in ('cs', 'ps', 'cs_act', 'ps_act'))
                      + r'\n')


def slot2_card(text):
    """The two lines are from one seqlock-protected sim-card-status snapshot."""
    rows = text.splitlines(keepends=True)
    if len(rows) != 2:
        return None
    for slot, raw in enumerate(rows, 1):
        m = _CARD_ROW.fullmatch(raw)
        if not m or int(m[1]) != slot or m[2] not in _CARD_LABELS or int(m[3]) >= 2**32:
            return None
        status, events, latest = m[2], int(m[3]), m[4]
        if (events == 0 and (status, latest) != ('NO_REPORT', 'NO_REPORT') or
                events > 0 and (latest == 'NO_REPORT' or latest not in (status, *_INIT_LABELS)) or
                events == 1 and latest in _INIT_LABELS and status != 'NO_REPORT'):
            return None
    if m[5] != 'NOT_SENT':
        return None
    if status.startswith('LOCK_') or status == 'SIM_LOCK_REQUIRED':
        status = 'LOCKED'
    # This interface provides no registration or reliable card generation.
    return Slot2Sample(0, events, status)


def slot2_v1(text):
    """One coherent ipc1 snapshot from the optional v1 driver interface."""
    m = _SLOT2_V1.fullmatch(text)
    if not m:
        return None
    epoch, events, status = int(m[1]), int(m[2]), m[3]
    if not 0 <= epoch <= events < 2**64 or (epoch == 0 and (events or status != 'NO_REPORT')):
        return None
    if status not in ('NO_REPORT', 'UNKNOWN', 'READY', 'CARD_NOT_PRESENT', 'CARD_ERROR',
                      'PIN_REQUIRED', 'PUK_REQUIRED', 'CARD_BLOCKED', 'LOCKED'):
        return None
    cs, ps, cs_act, ps_act = map(int, m.groups()[3:])
    for domain, act in ((cs, cs_act), (ps, ps_act)):
        if (domain == -1) != (act == -1) or max(domain, act) > 255 or (domain != -1 and status != 'READY'):
            return None
    return Slot2Sample(epoch, events, status, cs, ps, cs_act, ps_act)


def slot2_objects(sample):
    """No slot-1 identifiers, registration, data ports or bearer objects."""
    if sample.status not in ('READY', 'PIN_REQUIRED', 'PUK_REQUIRED', 'LOCKED', 'CARD_BLOCKED'):
        return {}
    # Use only registered domains. READY alone is card status, not RF evidence.
    locked = sample.status != 'READY'
    networks, tech = set(), 0
    for state, act in ((sample.cs, sample.cs_act), (sample.ps, sample.ps_act)):
        if not locked and state in (2, 6):
            networks.add({2: 1, 6: 5}[state])
            tech |= LTE if act == 33 else SIPC_2G.get(act, 0)
    # MM 3GPP registration 4 means unknown, including conflicting domains.
    reg = next(iter(networks)) if len(networks) == 1 else 4
    lock = LOCKS.get(sample.status, 0 if locked else 1)
    state = LOCKED if locked else REGISTERED if networks else 0
    modem = modem_props()
    # No selectable SIM slots, no exposed data plane and no indication that
    # either of the primary modem's interfaces belongs to this observer.
    modem.update(Sim=V('o', SIM2), SimSlots=V('ao', []), PrimarySimSlot=V('u', 0),
                 DeviceIdentifier=V('s', 'a22x-slot2'), Device=V('s', ''), Physdev=V('s', ''),
                 Plugin=V('s', 'a22x-observer'), PrimaryPort=V('s', ''), Ports=V('a(su)', []),
                 SupportedCapabilities=V('au', []), CurrentCapabilities=V('u', 0),
                 MaxBearers=V('u', 0), MaxActiveBearers=V('u', 0),
                 SupportedModes=V('a(uu)', []), CurrentModes=V('(uu)', (0, 0)),
                 SupportedIpFamilies=V('u', 0), PowerState=V('u', 0),
                 UnlockRequired=V('u', lock), State=V('i', state), AccessTechnologies=V('u', tech))
    return {
        MODEM2: {MM_MODEM: modem, MM_3GPP: {
            'Imei': V('s', ''), 'RegistrationState': V('u', reg), 'OperatorCode': V('s', ''),
            'OperatorName': V('s', ''), 'EnabledFacilityLocks': V('u', 0), 'SubscriptionState': V('u', 0),
            'EpsUeModeOperation': V('u', 0), 'Pco': V('a(ubay)', []), 'InitialEpsBearer': V('o', '/'),
            'InitialEpsBearerSettings': V('a{sv}', {}), 'PacketServiceState': V('u', 0)}},
        SIM2: {MM_SIM: {
            'Active': V('b', bool(networks)), 'SimIdentifier': V('s', ''), 'Imsi': V('s', ''), 'Eid': V('s', ''),
            'OperatorIdentifier': V('s', ''), 'OperatorName': V('s', ''), 'EmergencyNumbers': V('as', []),
            'PreferredNetworks': V('a(su)', []), 'Gid1': V('ay', b''), 'Gid2': V('ay', b''),
            'SimType': V('u', 1), 'EsimStatus': V('u', 0), 'Removability': V('u', 1)}},
    }


class ReadOnlySlot2:
    """Optional sidecar on the existing bus, with an independent lifetime."""
    def __init__(self, mode):
        if mode not in ('card', 'v1'):
            raise ValueError('unknown secondary source')
        self.source, self.parse = (SIM_STATUS, slot2_card) if mode == 'card' else (SIM2_STATE, slot2_v1)
        self.objects, self.ids = {}, []
        self.generation = self.previous = None
        self.bus = None
        self.warned = False

    def get(self, bus, sender, path, iface, name):
        return self.objects.get(path, {}).get(iface, {}).get(name)

    @staticmethod
    def reject(bus, sender, path, iface, method, args, inv):
        inv.return_dbus_error(I + '.Error.Core.Unsupported', 'Secondary modem is read-only')

    def withdraw(self):
        old, self.objects = self.objects, {}
        ids, self.ids = self.ids, []
        for handle in reversed(ids):
            self.bus.unregister_object(handle)
        if old:
            self.bus.emit_signal(None, ROOT, DBUS_OM, 'InterfacesRemoved',
                                 V('(oas)', (MODEM2, list(old[MODEM2]))))
            plane = getattr(self, 'plane', None)
            if plane is not None and plane.pending is not None and plane.pending.token is self:
                plane.cancel_prepare()
            services = getattr(self, 'services', None)
            if services is not None and services.owner.authority is not None:
                services.owner.authority.withdraw(1)

    nr = False

    def nr_overlay(self, objects):
        # A change of SCG alone must not rebuild the other MM properties.
        props = objects[MODEM2][MM_MODEM]
        tech = props['AccessTechnologies'].unpack()
        active = self.nr and tech & LTE
        if active and self.previous.ps == -1:
            # Settings can independently confirm pre-attachment PS.
            d = getattr(self, 'domains', None)
            active = (d and d.visible and d.current(self.last) and d.ps
                      and d.ps[:2] == (self.last.sample.ps, 33))
        current = tech | NR if active else tech & ~NR
        if current != tech:
            value = props['AccessTechnologies'] = V('u', current)
            if objects is self.objects:
                self.bus.emit_signal(None, MODEM2, DBUS_PROPS, 'PropertiesChanged',
                                     V('(sa{sv}as)', (MM_MODEM, {'AccessTechnologies': value}, [])))

    def publish(self, objects):
        self.nr_overlay(objects)
        registrations = []
        # 1E: only a line given a data plane (A22X_SIM2_NMDEV=1) has one.
        plane = getattr(self, 'plane', None)
        if plane is not None:
            objects = plane.overlay(objects)
        services = getattr(self, 'services', None)     # D18: per-SIM Voice/Messaging/USSD (A22X_PERSIM=1)
        if services is not None:
            objects = services.overlay(self, objects)
        try:
            for path in (SIM2, MODEM2):
                for interface, props in objects[path].items():
                    xml = ''.join('<property name="%s" type="%s" access="read"/>' %
                                  (name, value.get_type_string()) for name, value in props.items())
                    if interface == MM_MODEM:
                        xml += '<signal name="StateChanged"><arg type="i"/><arg type="i"/><arg type="u"/></signal>'
                    if isinstance(self, LocalSlot2):
                        xml += self.xml_extension(interface)
                    handler = self.reject
                    if plane is not None:
                        xml += plane.xml_extension(path, interface)
                        handler = plane.handler(self.reject)
                    if services is not None:
                        xml += services.xml_extension(path, interface)
                        handler = services.handler(handler)
                    handle = self.bus.register_object(path, info(interface, xml), handler, self.get, None)
                    if not handle:
                        raise RuntimeError('Cannot export observation')
                    registrations.append(handle)
        except Exception:
            for handle in reversed(registrations):
                self.bus.unregister_object(handle)
            raise
        self.objects, self.ids = objects, registrations
        self.bus.emit_signal(None, ROOT, DBUS_OM, 'InterfacesAdded', V('(oa{sa{sv}})', (MODEM2, objects[MODEM2])))

    def revise(self, objects, fresh=True):
        if fresh:
            self.nr_overlay(objects)
        plane = getattr(self, 'plane', None)
        if plane is not None:
            objects = plane.overlay(objects, fresh)
        services = getattr(self, 'services', None)
        if services is not None:
            objects = services.overlay(self, objects)
        old, self.objects = self.objects, objects
        for path, interfaces in objects.items():
            for interface, props in interfaces.items():
                changed = {k: v for k, v in props.items() if not old[path][interface][k].equal(v)}
                if changed:
                    self.bus.emit_signal(None, path, DBUS_PROPS, 'PropertiesChanged',
                                         V('(sa{sv}as)', (interface, changed, [])))
        before = old[MODEM2][MM_MODEM]['State'].unpack()
        after = objects[MODEM2][MM_MODEM]['State'].unpack()
        if before != after:
            self.bus.emit_signal(None, MODEM2, MM_MODEM, 'StateChanged', V('(iiu)', (before, after, 0)))

    def observe(self, sample):
        if sample is None:
            self.withdraw()
            return
        prev = self.previous
        if prev is not None:
            if self.parse is slot2_v1 and (not 0 <= sample.epoch - prev.epoch <= sample.events - prev.events or
                                           sample.events == prev.events and sample != prev or
                                           sample.epoch == prev.epoch and sample.status != prev.status):
                self.withdraw()
                return
            if sample == prev and self.objects:
                self.nr_overlay(self.objects)
                return
            if sample.epoch != prev.epoch or (self.parse is slot2_card and sample.events < prev.events):
                self.withdraw()
        self.previous = sample
        fresh = slot2_objects(sample)
        if not fresh:
            self.withdraw()
        elif self.objects:
            self.revise(fresh)
        else:
            self.publish(fresh)

    @staticmethod
    def generation_of(state):
        first = state.get('t_first', 0)
        if (type(first) is int and 0 < first < 2**32 and
                all(state.get(key) == 0 for key in ('error', 'stop', 'finished'))):
            return first
        return None

    def read(self, generation):
        # Bracket the slot read by the driver's startup clock and health.
        with open(self.source, 'rb') as f:
            data = f.read(513)
        if data is None and self.source == SIM2_V2_STATE:
            import errno
            raise BlockingIOError(errno.EAGAIN, 'SIM observation pending')
        if len(data) > 512:
            return None
        with open(STATE, 'rb') as f:
            raw = f.read(4097)
        if len(raw) > 4096:
            return None
        guard = {}
        for token in raw.decode('ascii').split():
            name, sep, value = token.partition('=')
            if not sep or name in guard:
                return None
            guard[name] = int(value, 0)
        if self.generation_of(guard) != generation:
            return None
        return self.parse(data.decode('ascii'))

    def poll(self, bus, state):
        try:
            generation = self.generation_of(state)
            if bus is None or generation is None:
                self.withdraw()
                return
            if self.bus is not bus or generation != self.generation:
                self.withdraw()
                self.bus, self.generation, self.previous = bus, generation, None
            try:
                sample = self.read(generation)
            except (OSError, ValueError):
                sample = None
            self.observe(sample)
            self.warned = False
        except (GLib.Error, OSError, RuntimeError, ValueError):
            # Failure to export the secondary observation cannot stop slot 1.
            try:
                self.withdraw()
            except GLib.Error:
                pass
            if not self.warned:
                print('Secondary modem observation unavailable', flush=True)
                self.warned = True



# Optional IPC1 v2. Each timestamp and ordinal comes from the same
# seqlock-protected read as the corresponding domain. No fallback to v1.
SIM2_V2_STATE = '/sys/kernel/debug/a22x_sms/sim2_v2'
SIM2_NR_V1 = '/sys/kernel/debug/a22x_sms/sim2_nr_v1'
_SLOT2_INDEX = r'(0|[1-9][0-9]{0,19})'
_SLOT2_V2 = re.compile(r'version=2 run_ns=' + _SLOT2_INDEX + r' channel=195' +
                       ''.join(' ' + key + '=' + _SLOT2_INDEX
                               for key in ('boundary', 'card_event', 'cs_event', 'ps_event')) +
                       r' (epoch=[^\n]+\n)')
_SLOT2_VISIBLE = frozenset(('READY', 'LOCKED', 'PIN_REQUIRED', 'PUK_REQUIRED', 'CARD_BLOCKED'))


class Slot2Evidence(NamedTuple):
    run_ns: int
    boundary: int
    card_event: int
    cs_event: int
    ps_event: int
    sample: Slot2Sample


def slot2_v2(text):
    if not text.isascii() or len(text) > 512:
        return None
    match = _SLOT2_V2.fullmatch(text)
    if not match:
        return None
    run, boundary, card, cs, ps = map(int, match.groups()[:5])
    sample = slot2_v1('version=1 ' + match[6])
    if (sample is None or not 0 < run < 2**64 - 1 or
            not sample.epoch <= boundary <= sample.events < 2**64 - 1):
        return None
    if (sample.status in _SLOT2_VISIBLE or sample.status in ('CARD_NOT_PRESENT', 'CARD_ERROR')) != bool(card):
        return None
    if card and (not boundary <= card <= sample.events or sample.status != 'READY' and card != boundary):
        return None
    for index, code in ((cs, sample.cs), (ps, sample.ps)):
        if bool(index) != (code != -1) or index and not boundary < index <= sample.events:
            return None
    stamps = [i for i in (card, cs, ps) if i]
    if len(set(stamps)) != len(stamps):
        return None
    return Slot2Evidence(run, boundary, card, cs, ps, sample)


def slot2_nr(e):
    """The driver holds the last SCG transition until PS LTE or the card changes."""
    if (e is None or e.sample.status != 'READY' or e.sample.ps not in (2, 6)
            or e.sample.ps_act != 33 or e.ps_event <= e.card_event):
        return False
    try:
        with open(SIM2_NR_V1, 'rb', buffering=0) as src:
            data = src.read(513)
        if not data or len(data) > 512:
            return False
        head, _, tail = data.decode('ascii').partition(' observed_boot_ns=')
        match = re.fullmatch(r'([1-9][0-9]{0,19}) scg=1\n', tail)
        # slot2_v2 enforces canonical field order, decimal spelling and channel.
        return bool(match and head.startswith('version=1 ') and
                    slot2_v2(head.replace('version=1 ', 'version=2 ', 1) + '\n') == e and
                    e.run_ns <= int(match[1]) <= time.clock_gettime_ns(time.CLOCK_BOOTTIME) < 2**64 - 1)
    except (OSError, TypeError, ValueError):
        return False


def slot2_follows(old, new):
    # Compare only within one driver instance. No historical domain is allowed
    # to acquire a different value without an intervening event of its own.
    if new.run_ns != old.run_ns:
        return False
    before, sample = old.sample, new.sample
    de = sample.epoch - before.epoch
    if not 0 <= de <= sample.events - before.events:
        return False
    if de:
        return new.boundary >= before.events + de
    if (new.boundary != old.boundary or sample.status != before.status or
            new.card_event != old.card_event and new.card_event <= before.events):
        return False
    cleared = False
    for name in ('cs', 'ps'):
        index = getattr(new, name + '_event')
        if index == getattr(old, name + '_event'):
            if (getattr(before, name) != getattr(sample, name) or
                    getattr(before, name + '_act') != getattr(sample, name + '_act')):
                return False
        elif not index:
            cleared = True
        elif index <= before.events:
            return False
    if cleared:
        # A bad 0805/3 clears both domains. Leave a distinct event for that
        # operation before either surviving domain could have been reported.
        first = before.events + 1
        if new.card_event == first:
            first += 1
        if first > sample.events or any(i and i <= first for i in (new.cs_event, new.ps_event)):
            return False
    return True


class ReadOnlySlot2V2(ReadOnlySlot2):
    def __init__(self):
        super().__init__('v1')
        self.source, self.parse = SIM2_V2_STATE, slot2_v2
        self.highest = self.cut = self.admitted = None

    @staticmethod
    def generation_of(state):
        if all(type(state.get(k)) is int and state[k] == 0 for k in ('blocked', 'error', 'stop', 'finished')):
            return ReadOnlySlot2.generation_of(state)
        return None

    def interrupt(self):
        # Keep the highest verified source counters across read failures.
        self.cut = self.admitted = self.previous = None
        self.withdraw()

    def update_evidence(self, bus, startup, first, last, nr=False):
        old = self.highest
        if (first is None or last is None or (first.run_ns // 1000000) & 0xffffffff != startup or
                not slot2_follows(first, last) or old is not None and
                (first.run_ns < old.run_ns or first.run_ns == old.run_ns and not slot2_follows(old, first))):
            self.interrupt()
            return
        self.highest = last
        if old is None or old.run_ns != first.run_ns or self.bus is not bus or self.cut is None:
            self.interrupt()
            self.bus = bus
            # The first readable image may be cached, including at startup.
            self.cut = first.sample.events
        sample = last.sample
        if sample.status not in _SLOT2_VISIBLE or last.card_event <= self.cut:
            self.admitted = self.previous = None
            self.withdraw()
            return
        if self.admitted is None or self.admitted[0] != sample.epoch:
            # At an epoch change READY itself starts an empty domain table.
            # Inside an interrupted epoch require a new definitive 0501/3.
            start = last.boundary if last.boundary > self.cut else last.card_event
            self.admitted = (sample.epoch, start)
        if last.cs_event <= self.admitted[1]:
            sample = sample._replace(cs=-1, cs_act=-1)
        if last.ps_event <= self.admitted[1]:
            sample = sample._replace(ps=-1, ps_act=-1)
        self.nr = nr and first == last and sample.ps != -1
        self.observe(sample)

    def poll(self, bus, state):
        try:
            startup = self.generation_of(state)
            if bus is None or startup is None:
                self.interrupt()
                return
            # Each read also rechecks driver health and the low ms startup
            # field. The two full run_ns values must agree across the reads.
            first = self.read(startup)
            nr = slot2_nr(first)
            last = self.read(startup) if first is not None else None
            self.update_evidence(bus, startup, first, last, nr)
        except (GLib.Error, OSError, RuntimeError, ValueError):
            try:
                self.interrupt()
            except (GLib.Error, OSError, RuntimeError):
                pass


# D6/D17. Never start a prompt, queue a retry, touch a data port or infer
# readiness from the other SIM. Expose one standard action to the active
# desktop's native settings only for the card selected by the owner.
class LocalSlot2(ReadOnlySlot2V2):
    target = '/sys/kernel/debug/a22x_sms/sim2_verify_v1'
    native = '/usr/bin/gnome-control-center'

    def __init__(self, selection):
        super().__init__()
        self.selection = None
        self.last = self.since = None
        self.spent = self.interrupted = False
        if re.fullmatch(r'[1-9]\d{0,19}(,[1-9]\d{0,19}){2}', selection, re.ASCII):
            parts = tuple(map(int, selection.split(',')))
            if all(0 < n < 2**64 - 1 for n in parts):
                self.selection = parts

    def xml_extension(self, interface):
        if interface == MM_SIM:
            return '<method name="SendPin"><arg name="pin" type="s" direction="in"/></method>'
        return ''

    @staticmethod
    def decorate(objects):
        if objects:
            m = objects[MODEM2][MM_MODEM]
            # WWAN panel filters modems with no radio capability. This is
            # GSM/UMTS capability, not a live technology or a data bearer.
            m.update(CurrentCapabilities=V('u', 4), SupportedCapabilities=V('au', [4]),
                     Model=V('s', 'MT6833 · SIM 2'), Plugin=V('s', 'a22x-ipc1'))
        return objects

    def publish(self, objects):
        super().publish(self.decorate(objects))

    def revise(self, objects):
        super().revise(self.decorate(objects))

    @staticmethod
    def witness(event):
        return event.run_ns, event.sample.epoch, event.card_event

    def crosscheck(self, startup, *, with_nr=False):
        before = self.read(startup)
        if before is None:
            return None
        nr = with_nr and slot2_nr(before)
        with open(SIM_STATUS, 'rt', encoding='ascii') as f:
            independent = slot2_card(f.read(513))
        after = self.read(startup)
        if (before != after or independent is None or
                independent.status != after.sample.status or
                after.run_ns // 1000000 & 0xffffffff != startup or
                not after.card_event or after.sample.status not in _SLOT2_VISIBLE):
            return None
        if with_nr:
            self.nr = nr
        return after

    def withdraw(self):
        inbox = getattr(self, '_sms2', None)
        if inbox is not None:
            # Do not publish a queued arrival for a departing slot.
            # Only a proven, independent survivor may drain its own prefix.
            inbox.slot_leaving = True
            if inbox.secondary_only or inbox.updating or (inbox.valid() and inbox.mask & 2):
                inbox.close()
        super().withdraw()

    def poll(self, bus, state):
        try:
            startup = self.generation_of(state)
            try:
                current = self.crosscheck(startup, with_nr=True) if bus is not None and startup else None
            except BlockingIOError as pending:
                # A deferred producer snapshot invalidates this entire observation.
                # Only the read-only poll may repeat under the original generation.
                import errno
                if pending.errno != errno.EAGAIN:
                    raise
                time.sleep(0.024)
                current = self.crosscheck(startup, with_nr=True)
            if (current is None or self.bus is not None and self.bus is not bus or
                    self.last is not None and not slot2_follows(self.last, current)):
                if self.last is not None:
                    self.interrupted = True
                self.withdraw()
                return
            self.bus, self.generation = bus, startup
            if self.last is not None and self.witness(current) != self.witness(self.last):
                self.interrupted = True
            if self.last is None:
                self.since = current.sample.events
            self.last = current
            # Do not advertise historical registration at the time we join.
            sample = current.sample
            if current.cs_event <= self.since:
                sample = sample._replace(cs=-1, cs_act=-1)
            if current.ps_event <= self.since:
                sample = sample._replace(ps=-1, ps_act=-1)
            self.observe(sample)
        except (GLib.Error, OSError, RuntimeError, TypeError, ValueError):
            if self.last is not None:
                self.interrupted = True
            try:
                self.withdraw()
            except GLib.Error:
                pass

        finally:
            inbox = getattr(self, '_sms2', None)
            if inbox is not None:
                inbox.valid()

    @staticmethod
    def desktop(bus, sender):
        if not sender or not sender.startswith(':'):
            return False
        def peer():
            values = bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
                                   'org.freedesktop.DBus', 'GetConnectionCredentials',
                                   V('(s)', (sender,)), GLib.VariantType.new('(a{sv})'),
                                   Gio.DBusCallFlags.NONE, 1500, None).unpack()[0]
            return int(values['UnixUserID']), int(values['ProcessID'])
        def login(*args):
            return subprocess.check_output(['/usr/bin/loginctl', *args], text=True, timeout=2,
                                           stderr=subprocess.DEVNULL).strip()
        uid, pid = peer()
        exe = Path('/proc') / str(pid) / 'exe'
        seat = login('show-seat', 'seat0', '-p', 'ActiveSession', '--value')
        if uid < 1 or pid < 2 or not re.fullmatch('[a-zA-Z0-9]+', seat):
            return False
        keys = ('Active', 'Remote', 'User', 'Type', 'LockedHint', 'Seat')
        state = dict(i.split('=', 1) for i in
                     login('show-session', seat, *['--property=' + k for k in keys]).splitlines())
        return (state == dict(zip(keys, ('yes', 'no', str(uid), 'wayland', 'no', 'seat0'))) and
                exe.parent.stat().st_uid == uid and os.path.samefile(exe, LocalSlot2.native) and
                peer() == (uid, pid))

    @staticmethod
    def submit(selection, args):
        # Standard MM D-Bus input stays on this device. No shell, argv,
        # environment, worker, temporary file, logging or retry loop.
        import struct
        value = args.get_child_value(0).get_string()
        if not re.fullmatch('[0-9]{4,8}', value):
            return False
        payload = bytearray(struct.pack('<QQQ', *selection))
        try:
            payload.extend(map(ord, value))
            del value
            fd = os.open(LocalSlot2.target, os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
            try:
                entry = os.fstat(fd)
                if (entry.st_uid != 0 or stat.S_IMODE(entry.st_mode) != 0o200 or
                        not stat.S_ISREG(entry.st_mode)):
                    raise OSError()
                if os.write(fd, payload) != len(payload):
                    raise OSError()
            finally:
                os.close(fd)
        finally:
            payload[:] = bytes(len(payload))
        return True

    def reject(self, bus, sender, path, iface, method, args, inv):
        def error(name):
            inv.return_dbus_error(I + '.Error.Core.' + name, 'SIM 2 action unavailable')
        if (path, iface, method) != (SIM2, MM_SIM, 'SendPin'):
            return error('Unsupported')
        try:
            if (self.spent or self.interrupted or self.bus is not bus or
                    self.selection is None or self.last is None or not self.objects or
                    self.last.sample.status != 'PIN_REQUIRED' or
                    self.witness(self.last) != self.selection or os.path.exists(RADIO_OFF)):
                return error('WrongState')
            if not self.desktop(bus, sender):
                return error('Unauthorized')
            prior = self.crosscheck(self.generation)
            if prior != self.last:
                self.interrupted = True
                return error('WrongState')
            self.spent = True
            if isinstance(self, SettingsSlot2):
                self.note('confirm', 0)
            if not self.submit(self.selection, args):
                self.spent = False
                return error('InvalidArgs')
            end = time.clock_gettime(time.CLOCK_BOOTTIME) + 10
        except Exception:
            return error('Failed')

        def verify():
            try:
                current = self.crosscheck(self.generation)
                if (current is None or not slot2_follows(prior, current) or
                        current.run_ns != prior.run_ns or self.bus is not bus or
                        time.clock_gettime(time.CLOCK_BOOTTIME) >= end):
                    return error('Failed') or False
                if current.sample.status == 'READY':
                    if (current.sample.epoch != prior.sample.epoch + 1 or
                            current.card_event <= prior.sample.events):
                        return error('WrongState') or False
                    if isinstance(self, SettingsSlot2):
                        self.unlocked(prior, current)
                    self.last = current
                    self.observe(current.sample)
                    inv.return_value(None)
                    return False
                if self.witness(current) != self.selection:
                    return error('WrongState') or False
                return True
            except Exception:
                error('Failed')
                return False
        GLib.timeout_add(200, verify)


class Slot2Domains:
    """UI supplement from the existing IPC1 PS and CS replies, scoped to one observation."""
    def __init__(self):
        self.drop()

    def drop(self):
        self.anchor = self.sleep_mark = self.start = self.ps = self.cs = None
        self.visible = False

    @staticmethod
    def mark():
        # BOOTTIME includes suspend. A resumed phone needs a new radio observation.
        return time.clock_gettime_ns(time.CLOCK_BOOTTIME) - time.monotonic_ns()

    def current(self, event):
        return (event is not None and event == self.anchor and
                not os.path.lexists(RADIO_OFF) and abs(self.mark() - self.sleep_mark) < 100_000_000)

    def begin(self, event):
        self.drop()
        if event is not None and event.sample.status == 'READY' and not os.path.lexists(RADIO_OFF):
            self.anchor = event
            self.sleep_mark = self.mark()
            self.start = time.clock_gettime_ns(time.CLOCK_BOOTTIME)

    def receive(self, event, data):
        # The lower layer has already validated the response type, slot, domain,
        # request sequence number, deadline and driver generation. Never join
        # two different observations, even when both card labels are READY.
        if not self.current(event) or not isinstance(data, dict):
            self.drop()
            return
        names = ('version', 'channel', 'run_ns', 'epoch', 'card_event', 'issued',
                 'op', 'phase', 'observed', 'enabled', 'reg', 'act', 'fenced')
        values = tuple(data.get(k) for k in names)
        op = 3 if self.ps is None else 2
        if (self.cs is not None or any(type(v) is not int for v in values) or
                values[:5] != (1, 195, event.run_ns, event.sample.epoch, event.card_event) or
                values[6:8] != (op, 2) or data['enabled'] != -1 or data['fenced'] != 0):
            self.drop()
            return
        reg, act = data['reg'], data['act']
        now = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        if (not self.start <= data['issued'] <= data['observed'] <= now or
                now - data['issued'] >= 4_000_000_000 or
                (self.ps is not None and self.ps[2] >= data['issued']) or
                reg not in (1, 2, 3, 4, 6) or
                act not in (1, 2, 3, 33, 255) or (reg in (2, 6) and act == 255)):
            self.drop()
            return
        reported = ((event.sample.ps, event.sample.ps_act) if op == 3 else
                    (event.sample.cs, event.sample.cs_act))
        if reported not in ((-1, -1), (reg, act)):
            self.drop()
        elif op == 3:
            self.ps = (reg, act, data['observed'])
        else:
            self.cs = (reg, act, data['observed'])

    def confirm(self, event):
        if self.cs is None or self.ps is None or not self.current(event):
            self.drop()
            return
        positive = {r for r in (self.cs[0], self.ps[0]) if r in (2, 6)}
        if len(positive) != 1:
            self.drop()
            return
        self.visible = True

    def decorate(self, view, event, shown):
        if (not self.visible or not self.current(event) or shown is None or
                shown.status != 'READY' or shown.epoch != event.sample.epoch or
                shown.events != event.sample.events):
            return
        # Only fill missing UI fields. Driver counters, cached unsolicited
        # reports, data ownership, service access and control paths stay separate.
        values = {}
        for domain, reply in (('cs', self.cs), ('ps', self.ps)):
            reading = (getattr(shown, domain), getattr(shown, domain + '_act'))
            if reading == (-1, -1):
                values[domain], values[domain + '_act'] = reply[:2]
            elif reading != reply[:2]:
                return
        if not values:
            return
        extra = slot2_objects(shown._replace(**values))
        for path, iface, keys in ((MODEM2, MM_MODEM, ('State', 'AccessTechnologies')),
                                  (MODEM2, MM_3GPP, ('RegistrationState',)),
                                  (SIM2, MM_SIM, ('Active',))):
            for key in keys:
                view[path][iface][key] = extra[path][iface][key]


class SettingsSlot2(LocalSlot2):
    """Native SIM2 settings for one selected card in this boot only.

    The controller may issue three diagnostic reads once. Only the local
    Settings UI can request a change. A successful response must be
    followed by an independent read of the setting. No automatic retry.
    """
    control = '/sys/kernel/debug/a22x_sms/sim2_settings_v1'
    response = '/sys/kernel/debug/a22x_sms/sim2_result_v1'
    columns = ('version', 'channel', 'run_ns', 'epoch', 'card_event',
               'issued', 'op', 'phase', 'observed', 'enabled', 'reg', 'act', 'fenced')
    clock = staticmethod(lambda: time.clock_gettime_ns(time.CLOCK_BOOTTIME))

    def __init__(self, selection):
        super().__init__(selection)
        self.ready_key = self.contact = None
        self.domains = Slot2Domains()
        self.mode = None
        self.active_query = self.closed = self.attempted = False
        self.lock_reference = None

    def facility_visible(self):
        # The API reports a bit mask. Preserve positive evidence across
        # a local unlock until the independent facility read takes over.
        event = self.last
        if event is None:
            return False
        key = self.witness(event)
        if event.sample.status == 'PIN_REQUIRED':
            self.lock_reference = event if key == self.selection else None
            return True
        if event.sample.status != 'READY':
            return False
        if key == self.ready_key and self.contact is self.bus and self.mode in (0, 1):
            if not self.mode:
                # A verified zero supersedes even an earlier PIN_REQUIRED.
                # It must never be replaced by that old evidence after a bus loss.
                self.lock_reference = None
            return self.mode == 1
        ref = self.lock_reference
        return (ref is not None and self.spent and self.witness(ref) == self.selection and
                self.ready_key in (None, key) and event.sample.epoch == ref.sample.epoch + 1 and
                event.card_event == event.boundary > ref.sample.events and slot2_follows(ref, event))

    def xml_extension(self, interface):
        methods = super().xml_extension(interface)
        if interface == MM_SIM:
            methods += ('<method name="EnablePin"><arg name="pin" type="s" direction="in"/>'
                        '<arg name="enabled" type="b" direction="in"/></method>')
        return methods

    def decorate(self, objects):
        view = super().decorate(objects)
        if view:
            view[MODEM2][MM_3GPP]['EnabledFacilityLocks'] = V('u', int(self.facility_visible()))
            self.domains.decorate(view, self.last, self.previous)
            home = getattr(self, 'profile_home', None)
            if (home and self.previous and self.previous.status == 'READY' and self.last and
                    self.witness(self.last) == getattr(self, 'profile_key', None) and SIM2 in view):
                view[SIM2][MM_SIM]['OperatorIdentifier'] = V('s', home)
        return view

    def withdraw(self):
        self.domains.drop()
        super().withdraw()

    def note(self, kind, op, reg=-1, act=-1):
        # Only the FS counter and operation classes. No method arguments,
        # subscriber identifiers, messages or error strings in logs.
        try:
            with open(STATE, 'rt', encoding='ascii') as f:
                found = re.findall(r'(?:^|\s)fs_total=([0-9]{1,20})(?=\s|$)', f.read(8192))
            total = int(found[0]) if len(found) == 1 else -1
        except Exception:
            total = -1
        try:
            print('SIM2 control', kind, op, reg, act, total, flush=True)
        except OSError:
            pass

    def unlocked(self, prior, now):
        # Called only by the native SendPin success path. The earlier guard
        # deliberately keeps that method spent even after a transition.
        if (self.contact is None and not self.closed and self.spent and
                self.witness(prior) == self.selection and prior.sample.status == 'PIN_REQUIRED' and
                now.sample.status == 'READY' and now.sample.epoch == prior.sample.epoch + 1 and
                now.card_event == now.boundary > prior.sample.events and slot2_follows(prior, now)):
            self.ready_key = self.witness(now)
            self.note('ready', 0)

    def poll(self, bus, state):
        super().poll(bus, state)
        if self.domains.anchor is not None and (self.contact is not bus or
                not self.domains.current(self.last) or not self.objects):
            visible = self.domains.visible
            self.domains.drop()
            if visible:
                self.refresh_mode()
        if self.closed:
            return
        if not self.objects or self.bus is not bus or self.last is None:
            if self.contact is not None:
                self.closed = True
                self.mode = None
            return
        if self.contact is not None:
            if self.witness(self.last) != self.ready_key or bus is not self.contact:
                self.closed = True
                self.mode = None
                self.refresh_mode()
            return
        if self.last.sample.status != 'READY':
            return
        if self.ready_key is None and self.witness(self.last) == self.selection and not self.interrupted:
            self.ready_key = self.selection
        if self.ready_key is None or self.witness(self.last) != self.ready_key:
            return
        self.contact = bus
        self.active_query = True
        self.domains.begin(self.last)
        self.exchange(3, self.initial)

    def alive(self):
        if (self.closed or self.contact is None or self.contact is not self.bus or
                self.last is None or not self.objects or os.path.exists(RADIO_OFF)):
            raise ValueError()
        fresh = self.crosscheck(self.generation)
        if (fresh is None or fresh.sample.status != 'READY' or
                self.witness(fresh) != self.ready_key or not slot2_follows(self.last, fresh)):
            raise ValueError()

    @staticmethod
    def open_node(path, direction, mode):
        fd = os.open(path, direction | os.O_CLOEXEC | os.O_NOFOLLOW)
        try:
            st = os.fstat(fd)
            if st.st_uid or stat.S_IMODE(st.st_mode) != mode or not stat.S_ISREG(st.st_mode):
                raise OSError()
            return fd
        except Exception:
            os.close(fd)
            raise

    def send(self, op, issued, based, args):
        import struct
        if op not in (1, 2, 3, 4, 5) or (op >= 4) != bool(based) or (op >= 4) != (args is not None):
            raise ValueError()
        frame = bytearray(struct.pack('<7Q', 1, *self.ready_key, issued, op, based))
        try:
            if args is not None:
                if (args.get_type_string() != '(sb)' or
                        args.get_child_value(1).get_boolean() != (op == 5)):
                    raise ValueError()
                value = args.get_child_value(0).get_string()
                if not re.fullmatch('[0-9]{4,8}', value):
                    raise ValueError()
                frame.extend(map(ord, value))
                del value
            fd = self.open_node(self.control, os.O_WRONLY, 0o200)
            try:
                if os.write(fd, frame) != len(frame):
                    raise OSError()
            finally:
                os.close(fd)
        finally:
            frame[:] = bytes(len(frame))

    def reply(self, op, issued):
        fd = self.open_node(self.response, os.O_RDONLY, 0o400)
        try:
            raw = os.read(fd, 513).decode('ascii')
        finally:
            os.close(fd)
        now = self.clock()
        if not (0 <= now - issued < 4_000_000_000 and 0 < len(raw) < 513 and raw.endswith('\n')):
            raise ValueError()
        fields = raw[:-1].split(' ')
        data = {}
        for k, token in zip(self.columns, fields, strict=True):
            name, sep, word = token.partition('=')
            if name != k or not sep or not re.fullmatch(r'-1|0|[1-9][0-9]{0,19}', word):
                raise ValueError()
            data[k] = int(word)
        if (tuple(data.values())[:7] != (1, 195, *self.ready_key, issued, op) or
                data['phase'] not in (1, 2) or data['fenced'] not in (0, 1)):
            raise ValueError()
        enabled, reg, act = (data[k] for k in ('enabled', 'reg', 'act'))
        if data['phase'] == 1:
            if (data['observed'], enabled, reg, act) != (0, -1, -1, -1):
                raise ValueError()
            return None
        if not issued <= data['observed'] <= now:
            raise ValueError()
        if op == 1:
            ok = enabled in (0, 1) and reg == act == -1 and not data['fenced']
        elif op in (2, 3):
            ok = enabled == -1 and 0 <= reg < 256 and 0 <= act < 256 and not data['fenced']
        else:
            ok = enabled == reg == act == -1 and data['fenced'] == 1
        if not ok:
            raise ValueError()
        return data

    def exchange(self, op, complete, based=0, args=None):
        def await_reply():
            try:
                self.alive()
                result = self.reply(op, issued)
                if result is None:
                    return True
                self.note('reply', min(op, 4), result['reg'], result['act'])
            except Exception:
                result = None
            complete(result)
            return False
        try:
            self.alive()
            self.note('start', op if op < 4 else 4)
            issued = self.clock()
            self.send(op, issued, based, args)
            GLib.timeout_add(60, await_reply)
        except Exception:
            complete(None)

    def refresh_mode(self):
        if self.objects and self.previous is not None:
            self.revise(slot2_objects(self.previous))

    def initial(self, data):
        if self.domains.anchor is not None:
            try:
                fresh = self.crosscheck(self.generation)
                if (fresh is None or fresh != self.last or self.witness(fresh) != self.ready_key or
                        self.contact is not self.bus or self.closed or not self.objects):
                    self.domains.drop()
                elif data is not None and data['op'] in (3, 2):
                    self.domains.receive(fresh, data)
                elif data is not None and data['op'] == 1:
                    self.domains.confirm(fresh)
                else:
                    self.domains.drop()
            except (GLib.Error, OSError, RuntimeError, TypeError, ValueError):
                self.domains.drop()
        if data is not None and data['op'] in (3, 2):
            self.exchange(data['op'] - 1, self.initial)
            return
        self.active_query = False
        if data is None or data['op'] != 1:
            self.domains.drop()
            self.closed = True
            self.note('unavailable', 0)
            return
        self.mode = data['enabled']
        self.refresh_mode()
        self.note('available', 1)

    def reject(self, bus, sender, path, iface, method, args, inv):
        if (path, iface, method) != (SIM2, MM_SIM, 'EnablePin'):
            return super().reject(bus, sender, path, iface, method, args, inv)
        def error(name):
            inv.return_dbus_error(I + '.Error.Core.' + name, 'SIM 2 setting unavailable')
        if (bus is not self.contact or self.closed or self.active_query or self.attempted or
                self.mode not in (0, 1)):
            return error('WrongState')
        try:
            if not self.desktop(bus, sender):
                return error('Unauthorized')
            self.alive()
            if args.get_type_string() != '(sb)' or not re.fullmatch('[0-9]{4,8}', args.get_child_value(0).get_string()):
                return error('InvalidArgs')
            target = int(args.get_child_value(1).get_boolean())
            if target == self.mode:
                return error('WrongState')
        except Exception:
            return error('Failed')
        self.active_query = True
        def fail():
            self.active_query = False
            self.closed = True
            self.note('unconfirmed', 0)
            error('Failed')
        def readback(data):
            if data is None or data['enabled'] != target:
                fail()
                return
            self.mode = target
            self.active_query = False
            self.refresh_mode()
            self.note('verified', 1)
            inv.return_value(None)
        def acknowledged(data):
            if data is None:
                fail()
                return
            self.exchange(1, readback)
        def checked(data):
            try:
                if (data is None or data['enabled'] != self.mode or self.mode == target or
                        self.attempted or not self.desktop(bus, sender)):
                    raise ValueError()
            except Exception:
                fail()
                return
            self.attempted = True
            self.exchange(4 + target, acknowledged, data['issued'], args)
        self.exchange(1, checked)


SIM2_SIGNAL_V1 = '/sys/kernel/debug/a22x_sms/sim2_signal_v1'
_SIGNAL2_MAX = (1 << 64) - 1
_SIGNAL2_TTL = 15_000_000_000
_SIGNAL2_TAIL = re.compile(r' observed_boot_ns=([1-9][0-9]{0,19}) metric=(gsm_asu|lte_rsrp) quality=(0|[1-9][0-9]{0,2})\n')


def signal2_quality(text, evidence, boottime_ns):
    """Call after equal bracketing slot2_v2() reads and admission of the same sample.

    Supply a fresh CLOCK_BOOTTIME in ns on every existing poll. A missing file,
    read error or admission failure must clear the old value, including on an
    otherwise identical sample. Never pass a historical row from another boot.
    """
    unknown = (0, False)
    if (type(text) is not str or len(text) > 512 or not text.isascii() or
            type(boottime_ns) is not int or not 0 < boottime_ns < _SIGNAL2_MAX):
        return unknown
    try:
        run, boundary, card = evidence.run_ns, evidence.boundary, evidence.card_event
        cs, ps, row = evidence.cs_event, evidence.ps_event, evidence.sample
        epoch, events, status = row.epoch, row.events, row.status
        a, b, x, y = row.cs, row.ps, row.cs_act, row.ps_act
    except AttributeError:
        return unknown
    if (any(type(i) is not int for i in (run, boundary, card, cs, ps, epoch, events, a, b, x, y))
            or status != 'READY' or not 0 < run <= boottime_ns
            or not 0 < epoch <= boundary <= card < events < _SIGNAL2_MAX
            or cs == ps or max(cs, ps) != events):
        return unknown
    family, network = None, None
    for event, reg, act in ((cs, a, x), (ps, b, y)):
        if (event, reg, act) == (0, -1, -1):
            continue
        if not card < event <= events or reg not in (2, 6) or act not in (1, 2, 3, 33):
            return unknown
        source = 'lte_rsrp' if act == 33 else 'gsm_asu'
        if family and (source != family or network != reg):
            return unknown
        family, network = source, reg
    prefix = (f'version=1 run_ns={run} channel=195 boundary={boundary} card_event={card}'
              f' cs_event={cs} ps_event={ps} epoch={epoch} events={events} status=READY'
              f' cs={a} ps={b} cs_act={x} ps_act={y}')
    if not text.startswith(prefix):
        return unknown
    match = _SIGNAL2_TAIL.fullmatch(text, len(prefix))
    if not match or match[2] != family:
        return unknown
    observed, value = int(match[1]), int(match[3])
    if not run <= observed <= boottime_ns or boottime_ns - observed >= _SIGNAL2_TTL:
        return unknown
    # The kernel emits floor(ASU*100/31) or its existing LTE percentage.
    scale = 40 if family == 'lte_rsrp' else 31
    if value > 100 or ((value * scale + 99) // 100) * 100 // scale != value:
        return unknown
    return value, True


def signal2_from_lane(e):
    """n079+: the latest SIM2 0706/3 report from a22x_sms/data_lane (sig2=count/len/gsm/lte/age_ms), scaled as the
    module scales SIM1 (LTE: RSRP byte 80..120 -> 100..0 %; GSM: dBm magnitude as ASU*100/31). Unknown when stale
    (15 s), when the SIM2 sample is not READY in one registered family, or when the bytes are out of range."""
    unknown = (0, False)
    try:
        m = re.search(r' sig2=(\d+)/(\d+)/(\d+)/(\d+)/(\d+)\b', _read_text(DATA_LANE))
        row = e.sample
    except (OSError, AttributeError):
        return unknown
    if not m or row.status != 'READY':
        return unknown
    count, _, gsm, lte, age = map(int, m.groups())
    acts = {a for r, a in ((row.cs, row.cs_act), (row.ps, row.ps_act)) if r in (2, 6)}
    if not count or age >= 15000 or len(acts) != 1:
        return unknown
    act = acts.pop()
    if act == 33:
        if not 44 <= lte <= 140:
            return unknown
        return (0 if lte >= 120 else 100 if lte <= 80 else (120 - lte) * 100 // 40), True
    if act in (1, 2, 3):
        if not gsm or gsm >= 127:
            return unknown
        asu = 0 if gsm > 112 else 31 if gsm < 52 else (113 - gsm) // 2
        return asu * 100 // 31, True
    return unknown


def slot2_sample_now():
    """One passive read of sim2_v2 for the 1A-1D helpers. The module may defer a snapshot (EAGAIN), which a text read
    turns into TypeError; any such read is simply unknown (None) and the caller tries again on a later poll."""
    try:
        with open(SIM2_V2_STATE, 'rb', buffering=0) as f:
            data = f.read(513)
        return slot2_v2(data.decode('ascii')) if data else None
    except (OSError, TypeError, ValueError, UnicodeDecodeError):
        return None


_SLOT2_MT = re.compile(r'version=1 channel=195 gaps=' + _SLOT2_INDEX +
                       r' phase=([0-3]) lost=([01]) offer_ns=' + _SLOT2_INDEX + r'\n')


class AutomaticCard(SettingsSlot2):
    """One incarnation of the secondary SIM. The desktop still owns settings."""
    def __init__(self, selection):
        super().__init__(selection)
        self.dormant = None
        self.signal_on = os.environ.get('A22X_SIM2_SIGNAL') == '1'
        self.mt_path = self.mt_handle = self.mt_props = self.mt_voice = None
        self.mt_floor = self.mt_stamp = None
        self.mt_announced = False
        self.mt_spent = (self.selection is None or
                         os.environ.get('A22X_SIM2_MT_RX') != 'one:' + selection)
        self.mt_start = self.mt_checked = self.clock() if self.signal_on or not self.mt_spent else 0

    voice = I + '.Modem.Voice'
    leg = I + '.Call'
    serial = 0
    mt_source = '/sys/kernel/debug/a22x_sms/sim2_mt_v1'
    mt_errors = (GLib.Error, OSError, RuntimeError, TypeError, ValueError)

    def decorate(self, objects):
        view = super().decorate(objects)
        if view and self.mt_voice:
            view[MODEM2][self.voice] = self.objects[MODEM2][self.voice]
        return view

    def mt_method(self, bus, sender, path, iface, method, args, inv):
        if (bus is self.bus and path == MODEM2 and iface == self.voice and
                method == 'ListCalls' and self.mt_voice):
            inv.return_value(V('(ao)', (self.objects[MODEM2][self.voice]['Calls'].unpack(),)))
            return
        return ReadOnlySlot2.reject(bus, sender, path, iface, method, args, inv)

    def mt_get(self, bus, sender, path, iface, name):
        if bus is self.bus and path == self.mt_path and iface == self.leg and self.mt_props:
            return self.mt_props.get(name)

    def mt_enable(self):
        # Expose Voice only during a fresh observation. No control methods.
        props = {'Calls': V('ao', []), 'EmergencyOnly': V('b', False),
                 'A22xCallManagement': V('b', False)}
        xml = ''.join('<property name="%s" type="%s" access="read"/>' %
                      (k, v.get_type_string()) for k, v in props.items())
        xml += ('<method name="ListCalls"><arg type="ao" direction="out"/></method>'
                '<signal name="CallAdded"><arg type="o"/></signal>'
                '<signal name="CallDeleted"><arg type="o"/></signal>')
        self.mt_voice = self.bus.register_object(MODEM2, info(self.voice, xml), self.mt_method,
                                                 self.get, None)
        if not self.mt_voice:
            raise RuntimeError('No secondary voice object')
        self.objects[MODEM2][self.voice] = props
        self.bus.emit_signal(None, ROOT, DBUS_OM, 'InterfacesAdded',
                             V('(oa{sa{sv}})', (MODEM2, {self.voice: props})))

    def mt_changed(self, path, iface, props):
        self.bus.emit_signal(None, path, DBUS_PROPS, 'PropertiesChanged',
                             V('(sa{sv}as)', (iface, props, [])))

    def mt_list(self, path, added):
        calls = V('ao', [path] if added else [])
        self.objects[MODEM2][self.voice]['Calls'] = calls
        self.mt_changed(MODEM2, self.voice, {'Calls': calls})
        if added or self.mt_announced:
            self.bus.emit_signal(None, MODEM2, self.voice, 'CallAdded' if added else 'CallDeleted',
                                 V('(o)', (path,)))
            self.mt_announced = added

    def mt_drop(self):
        path = self.mt_path
        if not path:
            return
        try:
            changed = {'State': V('i', 7), 'StateReason': V('i', 0)}
            self.mt_props.update(changed)
            self.mt_changed(path, self.leg, changed)
            self.bus.emit_signal(None, path, self.leg, 'StateChanged', V('(iiu)', (3, 7, 0)))
        finally:
            handle = self.mt_handle
            try:
                self.mt_list(path, False)
            finally:
                self.mt_path = self.mt_handle = self.mt_props = None
                self.mt_announced = False
                self.bus.unregister_object(handle)

    def mt_add(self):
        AutomaticCard.serial += 1
        path = ROOT + '/Call/sim2_%d' % AutomaticCard.serial
        props = dict(CALL_PROPS, Direction=V('i', 1), State=V('i', 3), StateReason=V('i', 2))
        xml = ''.join('<property name="%s" type="%s" access="read"/>' %
                      (k, v.get_type_string()) for k, v in props.items())
        xml += '<signal name="StateChanged"><arg type="i"/><arg type="i"/><arg type="u"/></signal>'
        handle = self.bus.register_object(path, info(self.leg, xml), ReadOnlySlot2.reject,
                                          self.mt_get, None)
        if not handle:
            raise RuntimeError('No secondary call object')
        self.mt_path, self.mt_handle, self.mt_props = path, handle, props
        self.mt_list(path, True)

    def mt_close(self):
        self.mt_spent = True
        try:
            self.mt_drop()
        except self.mt_errors:
            pass
        if self.mt_voice:
            v, self.mt_voice = self.mt_voice, None
            self.objects[MODEM2].pop(self.voice, None)
            try:
                self.bus.unregister_object(v)
                self.bus.emit_signal(None, ROOT, DBUS_OM, 'InterfacesRemoved',
                                     V('(oas)', (MODEM2, [self.voice])))
            except self.mt_errors:
                pass

    def mt_registered(self, e):
        expected = e.sample.cs, e.sample.cs_act
        if expected[0] not in (2, 6) or expected[1] not in (1, 2, 3, 33):
            return False
        shown = self.previous.cs, self.previous.cs_act
        if e.cs_event > self.since:
            return shown == expected
        # The old unsolicited row was masked on attachment. Only accept
        # an independent, post-attachment CS confirmation already validated
        # by this exact live settings session. No query or UI inference.
        proof = self.domains
        if (shown != (-1, -1) or not proof.visible or not proof.current(e) or
                proof.cs is None or proof.ps is None or proof.start is None):
            return False
        return (proof.cs[:2] == expected and
                self.mt_start <= proof.start <= proof.ps[2] < proof.cs[2] <= self.clock())

    def mt_ready(self):
        e = self.last
        return (self.objects and self.bus is not None and self.contact is self.bus and
                not self.closed and not self.active_query and self.selection is not None and
                e is not None and self.selection == self.ready_key == self.witness(e) and
                self.previous is not None and e.sample.status == 'READY' and
                e.cs_event > e.card_event and self.since is not None and self.mt_registered(e) and
                (e.sample.ps not in (2, 6) or e.sample.ps == e.sample.cs))

    def mt_read(self):
        # Exactly one short file. Both rows are part of the same d17_view.
        with open(self.mt_source, 'rb') as f:
            data = f.read(769)
        if not data or len(data) > 768:
            raise ValueError()
        row, sep, body = data.decode('ascii').partition('\n')
        hit = _SLOT2_MT.fullmatch(body)
        if not hit or not sep or slot2_v2(row + sep) != self.last:
            raise ValueError()
        gaps, phase, lost, stamp = map(int, hit.groups())
        if (lost or phase > 1 or max(gaps, stamp) >= 2**64 - 1 or
                bool(stamp) != bool(phase)):
            raise ValueError()
        return gaps, stamp

    def mt_poll(self):
        if self.mt_spent:
            return
        now = self.clock()
        if (now < self.mt_checked or now - self.mt_start >= 300_000_000_000 or
                self.closed or self.interrupted or os.path.lexists(RADIO_OFF)):
            self.mt_close()
            return
        self.mt_checked = now
        if not self.mt_ready():
            if self.mt_floor is not None:
                self.mt_close()
            return
        gaps, stamp = self.mt_read()
        after = self.clock()
        if after < now or after - self.mt_start >= 300_000_000_000:
            self.mt_close()
            return
        self.mt_checked = after
        if self.mt_floor is None:
            if stamp:
                self.mt_close()
            else:
                self.mt_floor = gaps, after
            return
        if (gaps != self.mt_floor[0] or
                (self.mt_stamp is not None and self.mt_stamp != stamp) or
                stamp and (not self.mt_floor[1] < stamp <= after or
                           after - stamp >= 90_000_000_000)):
            self.mt_close()
            return
        # A registered LTE session may furnish the quiet pre-CSFB floor.
        # An LTE observation must never be shown as an incoming CS leg.
        if stamp and self.last.sample.cs_act == 33:
            self.mt_close()
            return
        if stamp and self.mt_stamp is None:
            self.mt_stamp = stamp
            self.mt_enable()
            self.mt_add()

    def signal_admitted(self, e):
        """Raw registration or separately confirmed, same-session readings."""
        if self.previous is None or self.since is None or e.sample.status != 'READY':
            return False
        for domain in ('cs', 'ps'):
            event = getattr(e, domain + '_event')
            if not event:
                continue
            fields = (domain, domain + '_act')
            expected = tuple(getattr(e.sample, name) for name in fields)
            shown = tuple(getattr(self.previous, name) for name in fields)
            if event > self.since:
                if shown != expected:
                    return False
            else:
                d = self.domains
                if (shown != (-1, -1) or not d.visible or not d.current(e) or
                        d.cs is None or d.ps is None or d.start is None or
                        not self.mt_start <= d.start <= d.ps[2] < d.cs[2] <= self.clock() or
                        getattr(d, domain)[:2] != expected):
                    return False
        return True

    def signal_read(self, e):
        # The first verified crosscheck already produced line.last.
        # Bracket this independent read even when the SIM sample is unchanged.
        try:
            if self.signal_admitted(e):
                with open(SIM2_SIGNAL_V1, 'rb') as src:
                    data = src.read(513)
                if (data and len(data) <= 512 and self.read(self.generation) == e and
                        self.last == e and self.signal_admitted(e)):
                    result = signal2_quality(data.decode('ascii'), e, self.clock())
                    if result[1]:
                        return result
        except OSError:
            pass
        return signal2_from_lane(e)

    def signal_set(self, result):
        if not self.objects:
            return
        props = self.objects[MODEM2][MM_MODEM]
        value = V('(ub)', result)
        if not props['SignalQuality'].equal(value):
            props['SignalQuality'] = value
            try:
                self.mt_changed(MODEM2, MM_MODEM, {'SignalQuality': value})
            except self.mt_errors:
                pass

    def stop_receivers(self):
        if self.signal_on:
            self.signal_set((0, False))
        if not self.mt_spent or self.mt_voice:
            self.mt_close()

    def receivers(self, binding):
        if self.mt_spent and not self.signal_on:
            return
        d, e = binding.owner, self.last
        if (getattr(d, 'sim2', None) is not binding or binding.line is not self or not d.owns_bus_name or
                d.bus is not self.bus or self.bus is None or binding.flight is not None or
                e is None or self.interrupted or self.closed or self.selection is None or
                self.selection != self.witness(e) or
                self.selection != binding.candidate or self.selection[:2] != binding.fence):
            self.stop_receivers()
            return
        if (not self.objects or self.contact is not self.bus or self.ready_key != self.selection or
                binding.last != e or self.active_query or self.dormant is not None):
            if self.signal_on:
                self.signal_set((0, False))
            if self.mt_floor is not None:
                self.mt_close()
            return
        if self.signal_on:
            try:
                quality = self.signal_read(e)
            except self.mt_errors:
                quality = 0, False
            self.signal_set(quality)
        if not self.mt_spent:
            try:
                self.mt_poll()
            except self.mt_errors:
                self.mt_close()

    def withdraw(self):
        self.stop_receivers()
        super().withdraw()

    def initial(self, data):
        # Capture *only* two independent negative registration replies in the
        # same epoch, before confirm() drops the non-registered domain table.
        d = self.domains
        idle = (data is not None and data.get('op') == 1 and
                data.get('enabled') in (0, 1) and not data.get('fenced', 1) and
                self.last is not None and d.current(self.last) and d.cs and d.ps and
                d.cs[:2] == d.ps[:2] == (1, 255) and not self.last.cs_event and
                not self.last.ps_event and self.last.sample.status == 'READY')
        super().initial(data)
        if idle and not self.closed and not self.active_query and self.mode in (0, 1):
            self.dormant = self.last, self.clock()


class AutomaticSecond:
    """Rebind on live card changes. Distinguish radio enable from data routing."""
    root = '/run'
    line_type = AutomaticCard
    quiet_ns = 2_000_000_000
    max_age = 8_000_000_000
    clock = staticmethod(time.monotonic_ns)
    elapsed = staticmethod(lambda: time.clock_gettime_ns(time.CLOCK_BOOTTIME))

    def __init__(self, owner):
        self.owner = owner
        self.probe = LocalSlot2('')
        self.line = self.last = self.candidate = None
        self.quiet = self.wake = None
        self.flight = None
        self.fence = None
        self.serial = 0
        self.flight_run = None
        self.profile = None
        option = os.environ.get('A22X_SIM2_PROFILES')
        if option in ('home', 'initial'):
            from sim2_profile import AutomaticProfile
            from types import SimpleNamespace
            api = SimpleNamespace(PROVIDERS=PROVIDERS, APNS_CONF=APNS_CONF,
                DATA_PROFILE_FILE=DATA_PROFILE_FILE, _data_profiles=_data_profiles,
                MODEM=MODEM, MODEM2=MODEM2, MM_MODEM=MM_MODEM, PROPS=PROPS,
                apn_auto=apn_auto, initial_profile=initial_profile, APN_FILE=APN_FILE, CALLS=CALLS, SWITCH=SWITCH)
            self.profile = AutomaticProfile(self, api, option == 'initial')

    def invalidate_settings(self, *args):
        if self.profile:
            self.profile.policy_changed()

    @property
    def objects(self):
        return self.line.objects if self.line else {}

    def detach(self):
        line, self.line = self.line, None
        if self.profile:
            self.profile.reset()
        self.candidate = self.quiet = self.wake = None
        if line is not None:
            line.interrupted = line.closed = True
            line.contact = line.ready_key = line.mode = line.dormant = None
            try:
                line.withdraw()
            finally:
                line.bus = None

    def idle(self):
        d = self.owner
        return (d.owns_bus_name and not d.call_current() and not d.ims_owns_voice()
                and not d.ims_stopping and not d.ims_pending_end and not d.voice
                and not d.outbox and d.mms.context is None and not d.cs_closing
                and all(getattr(d, name) is None for name in
                        ('ussd_inv', 'ussi_id', 'ussi_probe', 'cs_query', 'cs_action', 'cb_pending'))
                and PROPS[MODEM][I + '.Modem.Modem3gpp.Ussd']['State'].unpack() == 1)

    @staticmethod
    def port(s):
        return (s.get('d17c_ready') == 1 and
                all(type(s.get(k)) is int and s[k] == 0 for k in
                    ('d17c_uncertain', 'blocked', 'stop', 'finished', 'error',
                     'd17q_seq1', 'd17q_bad1', 'd17q_seq0', 'd17q_bad0',
                     'dpm_lost', 'irq_rc', 'sms_bad'))
                and type(s.get('sms_seen')) is int and s['sms_seen'] == s.get('sms_acked'))

    @staticmethod
    def status():
        with open(STATE, 'rb') as f:
            data = f.read(4097)
        if len(data) > 4096:
            raise ValueError()
        state = {}
        for part in data.decode('ascii').split():
            key, value = part.split('=', 1)
            if not key or key in state:
                raise ValueError()
            state[key] = int(value, 0)
        return state

    def awake(self):
        # Use the same edge as Modemd.radio(), including its grace period
        # for IMS. Turning data off hours after Wi-Fi is not flight mode.
        return not (os.path.lexists(RADIO_OFF) or
                    os.path.lexists(SWITCH) and airplane() and
                    abs(self.owner.off_at - self.owner.blocked_at) < 6)

    def claim(self, run):
        # Spending the boot-local claim precedes the only write. Even a short
        # write, service restart or reply lost across suspend cannot replay it.
        path = os.path.join(self.root, 'a22x-secondary-normal-%d' % run)
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY |
                     os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
        os.close(fd)

    @staticmethod
    def emit(off, valid):
        # Deliberately do not use command(), which retries on a busy queue.
        value = b'raw1 0107010100' if off else b'raw1 0107010202'
        fd = os.open(CALLS, os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
        try:
            a = os.fstat(fd)
            if (a.st_uid or a.st_gid or not stat.S_ISREG(a.st_mode) or a.st_nlink != 1
                    or stat.S_IMODE(a.st_mode) != 0o600 or not valid()):
                return False
            return os.write(fd, value) == len(value)
        finally:
            os.close(fd)

    def enable(self, line, current, generation):
        item, line.dormant = line.dormant, None
        local_edge = (line.spent and line.selection and line.ready_key == line.witness(current)
                      and line.selection[0] == current.run_ns
                      and line.selection[1] + 1 == current.sample.epoch)
        if (not item or item[0] != current or line.closed or line.attempted
                or self.flight_run == current.run_ns or line.interrupted and not local_edge):
            return

        def valid():
            s = self.status()
            return (self.port(s) and self.idle() and self.flight is None and self.awake()
                    and self.probe.generation_of(s) == generation and s.get('d17q_reg1') == 0
                    and self.probe.crosscheck(generation) == current and line is self.line
                    and line.contact is line.bus is self.owner.bus and line.last == current
                    and not line.active_query and line.witness(current) == line.ready_key
                    and not current.cs_event and not current.ps_event
                    and 0 <= self.elapsed() - item[1] < self.max_age
                    and abs(self.elapsed() - self.clock() - self.wake) < 100_000_000)

        if valid():
            try:
                self.claim(current.run_ns)
                queued = self.emit(False, valid)
            except (OSError, RuntimeError, TypeError, ValueError):
                queued = False
            line.note('normal-queued' if queued else 'normal-held', 0)

    def flight_changed(self, off):
        # Only an actual transition acknowledged by the primary controller
        # can request a second transition. Never infer this from weak service.
        # A flight edge ends the lease immediately, including a fast
        # on/off reversal between two observations.
        if self.profile:
            self.profile.interrupt_registration()
        if type(self.line) is AutomaticCard:
            self.line.stop_receivers()
        inbox = getattr(self.line, '_sms2', None)
        if inbox is not None:
            inbox.close()
        self.serial += 1
        if self.last is not None:
            self.flight_run = self.last.run_ns
        self.flight = off, self.serial, self.elapsed()
        GLib.timeout_add(300, self.follow, self.serial)

    def follow(self, serial):
        item = self.flight
        if item is None or item[1] != serial:
            return False
        self.flight = None
        off, _, then = item

        def valid():
            s = self.status()
            return (self.serial == serial and self.owner.owns_bus_name
                    and self.probe.generation_of(s) is not None
                    and bool(os.path.lexists(RADIO_OFF)) == off and (off or self.awake())
                    and self.port(s) and 0 <= self.elapsed() - then < self.max_age)

        try:
            queued = valid() and self.emit(off, valid)
        except (OSError, RuntimeError, TypeError, ValueError):
            queued = False
        print('SIM2 airplane transition', 'queued' if queued else 'unconfirmed', flush=True)
        return False

    def poll(self, bus, state):
        try:
            self.advance(bus, state)
        except (GLib.Error, OSError, RuntimeError, ValueError, TypeError, KeyError):
            try:
                self.detach()
            except (GLib.Error, OSError, RuntimeError):
                pass

    def advance(self, bus, state):
        gen = self.probe.generation_of(state)
        if (bus is None or bus is not self.owner.bus or not self.owner.owns_bus_name or
                gen is None or self.flight is not None or not self.awake()):
            self.detach()
            return
        try:
            current = self.probe.crosscheck(gen)
        except BlockingIOError as e:
            # One passive resample for a deferred producer snapshot, as
            # in LocalSlot2. No operation is issued until both reads agree.
            import errno
            if e.errno != errno.EAGAIN:
                raise
            time.sleep(0.024)
            current = self.probe.crosscheck(gen)
        old = self.last
        if current is None or old is not None and (
                current.run_ns < old.run_ns or current.run_ns == old.run_ns
                and not slot2_follows(old, current)):
            self.detach()
            return
        self.last = current
        key = self.probe.witness(current)
        now = self.clock()
        mark = self.elapsed() - now
        if self.line is not None and self.line.bus is not bus:
            self.detach()
        if self.candidate != key:
            # Preserve a local unlock callback through its one permitted edge.
            line = self.line
            if (line and line.spent and not line.closed and line.contact is None
                    and line.selection and line.selection[0] == key[0]
                    and line.selection[1] + 1 == key[1] and current.sample.status == 'READY'
                    and current.card_event == current.boundary and line.last is not None
                    and slot2_follows(line.last, current)):
                self.candidate, self.quiet, self.wake = key, now, mark
                self.fence = key[:2]
            else:
                self.detach()
                self.candidate, self.quiet, self.wake = key, now, mark
        if abs(mark - self.wake) >= 100_000_000:
            if self.profile:
                self.profile.interrupt_registration()
            self.quiet, self.wake = now, mark
        if self.line is None:
            if now - self.quiet < self.quiet_ns:
                return
            self.line = self.line_type(','.join(map(str, key)))
            plane = getattr(self.owner, 'data2', None)
            if plane is not None:
                self.line.plane = plane
            persim = getattr(self.owner, 'persim', None)
            if persim is not None:
                # D18: Modem/1 owns SIM2's calls; the one-shot MT observer would export a second Voice.
                self.line.services = persim
                self.line.mt_spent = True
            # Never grant a new control attempt on the same interrupted
            # generation, even if a duplicate 0501 increments card_event.
            if self.fence == key[:2]:
                self.line.interrupted = self.line.closed = True
            self.fence = key[:2]
        line = self.line
        if (line.contact is None and (not self.port(state) or not self.idle() or
                now - current.run_ns < 16_000_000_000 or now - self.quiet < self.quiet_ns)):
            LocalSlot2.poll(line, bus, state)
        else:
            line.poll(bus, state)
        if line.last is None or not line.objects or self.probe.witness(line.last) != key:
            self.detach()
            return
        if type(line) is AutomaticCard:
            line.receivers(self)
        if line.dormant and (not self.idle() or not self.port(state)):
            if self.elapsed() - line.dormant[1] >= self.max_age:
                line.dormant = None
            return
        if line.dormant is not None:
            self.enable(line, current, gen)
        if self.profile and line is self.line:
            self.profile.track(line, current)


class RadioEvents:
    """Optional level-triggered v1 interface. A token contains no modem payload."""
    def __init__(self, owner):
        self.owner = owner
        self.path = os.path.join(os.path.dirname(CALLS), 'events_v1')
        self.fd = None
        self.watch = self.timer = 0
        self.disabled = self.stopped = False
        self.fault = False
        self.arm()

    def arm(self):
        if not self.timer and not self.stopped:
            self.timer = GLib.timeout_add(150, self._tick)

    def _active(self):
        d = self.owner
        return any(x is not None for x in (d.ussd_inv, d.ussi_probe, d.ussi_id,
                                           d.cb_pending, d.cs_action))

    def _detach(self, in_watch=False):
        if self.watch and not in_watch:
            GLib.source_remove(self.watch)
        self.watch = 0
        fd, self.fd = self.fd, None
        if fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass

    def stop(self):
        self.stopped = True
        self._detach()
        if self.timer:
            GLib.source_remove(self.timer)
            self.timer = 0

    def _fallback(self, in_watch=False):
        # A nonconforming device, error, or removal must never leave a hot watch.
        self.disabled = True
        self._detach(in_watch)
        self.arm()
        return False

    def _scan(self):
        self.fault = False
        try:
            self.owner.call_poll()
        except Exception:
            self.fault = True
        if self.fault:
            return False
        if self._active():
            self.arm()
        return True

    def _tick(self):
        # Original cadence when unavailable, or while any time-limited operation is pending.
        if self.fd is not None and not self._active():
            self.timer = 0
            return False
        if not self._scan() and self.fd is not None:
            self._fallback()
        if self.fd is not None and not self._active():
            self.timer = 0
            return False
        return True

    def _ack(self):
        # This is deliberately before all reads of the histories. An event racing
        # any of those reads leaves readiness set for the next GLib iteration.
        return os.read(self.fd, 3) == b'v1\n'

    def _ready(self, source, condition):
        if self.fd is None or self.stopped:
            return False
        try:
            if (condition & (GLib.IO_ERR | GLib.IO_HUP | GLib.IO_NVAL)
                    or not condition & GLib.IO_IN or not self._ack() or not self._scan()):
                return self._fallback(True)
        except (OSError, ValueError, RuntimeError):
            return self._fallback(True)
        return True

    def check(self):
        # Run from the existing 2 s poll only, including the regular fallback
        # scan. No periodic alarm or wakeup source is added.
        if self.disabled or self.stopped:
            return
        try:
            if self.fd is None:
                try:
                    self.fd = os.open(self.path, os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC | os.O_NOFOLLOW)
                except FileNotFoundError:
                    return   # modemd can start before the driver
                if not self._ack():
                    return self._fallback()
                mask = GLib.IO_IN | GLib.IO_ERR | GLib.IO_HUP | GLib.IO_NVAL
                self.watch = GLib.io_add_watch(self.fd, GLib.PRIORITY_DEFAULT, mask, self._ready)
                if not self.watch:
                    return self._fallback()
            elif not os.path.samestat(os.fstat(self.fd), os.stat(self.path, follow_symlinks=False)):
                return self._fallback()
            if not self._scan():
                return self._fallback()
        except (OSError, ValueError, TypeError, RuntimeError, GLib.Error):
            return self._fallback()


# Single-SIM recovery only. This is not a DDS selector. The ModemManager
# device is tied to NetworkManager by Udi, Interface and DeviceId together.
_NM = 'org.freedesktop.NetworkManager'
_NM_ROOT = '/org/freedesktop/NetworkManager'
_NM_SETTINGS = _NM + '.Settings.Connection'
_NM_ACTIVE = _NM + '.Connection.Active'
_NM_DBUS = 'org.freedesktop.DBus'
_NM_OWNER = (_NM_DBUS, '/org/freedesktop/DBus', _NM_DBUS, 'GetNameOwner', V('(s)', (_NM,)), '(s)')


class _NMIncomplete(Exception):
    pass


class _NMRefused(Exception):
    pass


def _nm_need(condition):
    if not condition:
        raise _NMIncomplete


def _nm_clock():
    return time.clock_gettime(time.CLOCK_BOOTTIME)


def _nm_values(owner, path, interface):
    return owner, path, _NM_DBUS + '.Properties', 'GetAll', V('(s)', (interface,)), '(a{sv})'


def _nm_field(props, name, sig, fallback=None):
    item = props.lookup_value(name, None)
    if item is None and fallback is not None:
        return fallback
    _nm_need(item is not None and item.get_type_string() == sig)
    return item.unpack()


def _nm_paths(props, name, kind):
    paths = _nm_field(props, name, 'ao')
    _nm_need(len(paths) <= 64 and len(set(paths)) == len(paths))
    _nm_need(all(re.fullmatch(_NM_ROOT + '/' + kind + r'/[0-9]+', p) for p in paths))
    return tuple(sorted(paths))


class _NMProfile(NamedTuple):
    path: str
    uuid: str
    version: int
    pinned: bool
    enabled: bool


class _NMLink(NamedTuple):
    owner: str
    device: str
    profile: _NMProfile
    active: str


def _nm_profile(owner, path, sim, modem, roaming, port=IFACE, sim_bound=False, *, network=None, required_id=None):
    # GetSettings excludes secrets. Inspect only the binding and policy keys,
    # never log the reply, fetch credentials or change connection settings.
    # port: the NM device name of this modem. sim_bound (1E only): a profile
    # restricted to this SIM's non-empty identifier counts as pinned, because
    # NM refuses it on a modem with another sim-id (nm-modem.c, 1.52).
    raw = yield owner, path, _NM_SETTINGS, 'GetSettings', None, '(a{sa{sv}})'
    sections = {}
    for i in range(raw.n_children()):
        section = raw.get_child_value(i)
        key = section.get_child_value(0).get_string()
        if key in ('connection', 'gsm'):
            _nm_need(key not in sections)
            sections[key] = section.get_child_value(1)
    con = sections['connection']
    if _nm_field(con, 'type', 's') != 'gsm':
        return None
    gsm = sections['gsm']
    uid = _nm_field(con, 'uuid', 's')
    _nm_need(re.fullmatch('[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}', uid))
    iface = _nm_field(con, 'interface-name', 's', '')
    dev = _nm_field(gsm, 'device-id', 's', '')
    if (iface and iface != port or dev and dev != modem['DeviceIdentifier'].unpack()
            or roaming and _nm_field(gsm, 'home-only', 'b', False)):
        return None
    pinned = bool(iface and dev)
    if network is None:
        network = PROPS[MODEM][MM_3GPP]
    if required_id is not None:
        _nm_need(_nm_field(gsm, 'sim-id', 's', '') == required_id)
    for field, expected in (('sim-id', sim['SimIdentifier']), ('sim-operator-id', sim['OperatorIdentifier']),
                            ('network-id', network['OperatorCode'])):
        restriction = _nm_field(gsm, field, 's', '')
        if restriction and restriction != expected.unpack():
            return None
        if field == 'sim-id' and restriction and sim_bound:
            pinned = True
    meta = yield _nm_values(owner, path, _NM_SETTINGS)
    version = _nm_field(meta, 'VersionId', 't')
    _nm_need(version > 0)
    return _NMProfile(path, uid, version, pinned, _nm_field(con, 'autoconnect', 'b', True))


def _nm_snapshot(owner, mode, previous, resumed, roaming, port=IFACE, sim_bound=False):
    root = yield _nm_values(owner, _NM_ROOT, _NM)
    if not all(_nm_field(root, key, 'b') for key in ('NetworkingEnabled', 'WwanEnabled', 'WwanHardwareEnabled')):
        raise _NMRefused
    devices = _nm_paths(root, 'Devices', 'Devices')
    active_paths = _nm_paths(root, 'ActiveConnections', 'ActiveConnection')
    modem, sim = PROPS[MODEM][MM_MODEM], PROPS[SIM][MM_SIM]
    matches, radios = [], 0
    for path in devices:
        dev = yield _nm_values(owner, path, _NM + '.Device')
        name = _nm_field(dev, 'Interface', 's')
        same_if = name == port
        same_udi = _nm_field(dev, 'Udi', 's') == MODEM
        if _nm_field(dev, 'DeviceType', 'u') != 8:
            # With 1E the modem's device name is not the netdev: no other
            # device may claim either name.
            _nm_need(not same_if and not same_udi and name != IFACE)
            continue
        radios += 1
        props = yield _nm_values(owner, path, _NM + '.Device.Modem')
        same_id = _nm_field(props, 'DeviceId', 's') == modem['DeviceIdentifier'].unpack()
        if same_if or same_udi or same_id:
            _nm_need(same_if and same_udi and same_id)
            matches.append((path, dev))
    _nm_need(len(matches) == 1)
    device, dev = matches[0]
    if not (_nm_field(dev, 'Managed', 'b') and _nm_field(dev, 'Autoconnect', 'b')):
        raise _NMRefused
    available = _nm_paths(dev, 'AvailableConnections', 'Settings')
    _nm_need(available)
    active = _nm_field(dev, 'ActiveConnection', 'o')
    state = _nm_field(dev, 'State', 'u')
    phase, reason = _nm_field(dev, 'StateReason', '(uu)')
    _nm_need(phase == state and state == (30 if active == '/' else 100))
    attached = []
    for path in active_paths:
        item = yield _nm_values(owner, path, _NM_ACTIVE)
        if _nm_field(item, 'Type', 's') != 'gsm':
            continue
        bound = _nm_paths(item, 'Devices', 'Devices')
        profile = _nm_field(item, 'Connection', 'o')
        if device in bound or path == active:
            _nm_need(bound == (device,) and path == active and profile in available)
            _nm_need(_nm_field(item, 'State', 'u') == 2 and _nm_field(dev, 'IpInterface', 's') == IFACE)
            attached.append((profile, _nm_field(item, 'Uuid', 's')))
        else:
            _nm_need(profile not in available)
    if active != '/':
        if reason != 0:
            raise _NMRefused
        _nm_need(len(attached) == 1)
        path, uid = attached[0]
        profile = yield from _nm_profile(owner, path, sim, modem, roaming, port, sim_bound)
        if not profile or not profile.enabled:
            raise _NMRefused
        _nm_need(profile.uuid == uid and (radios == 1 or profile.pinned))
        link = _NMLink(owner, device, profile, active)
        # Never tear down an activation not witnessed while the MM bearer
        # was connected on the same SIM, owner and previous publication.
        _nm_need(mode == 'watch' or previous == link)
        return link, devices, active_paths, available, reason
    _nm_need(mode == 'up' and not attached and _nm_field(dev, 'IpInterface', 's', '') in ('', IFACE))
    # A user disconnect is not a request for recovery. Only a recent
    # successful, directed deactivation of this link may explain reason 39.
    # Only NONE, loss of carrier, or the acknowledged local release.
    # Do not translate policy, registration or setup failures into retries.
    if not (reason in (0, 25) or reason == 39 and resumed):
        raise _NMRefused
    _nm_need(previous is not None and previous.profile.path in available)
    target = previous._replace(active='/')
    profile = yield from _nm_profile(owner, target.profile.path, sim, modem, roaming, port, sim_bound)
    if not profile or not profile.enabled:
        raise _NMRefused
    _nm_need(profile == target.profile and (radios == 1 or profile.pinned))
    _nm_need(owner == target.owner and device == target.device)
    return target, devices, active_paths, available, reason


class _SmsLease(NamedTuple):
    channel: int
    run_ns: int
    epoch: int
    boundary: int
    first: int


class _SmsCapture(NamedTuple):
    """Immutable metadata and original record references, sealed at RX commit.

    A future independent ingress owner must supply this object. The current
    card snapshot and the legacy file spool cannot construct it.
    """
    source: object
    lease: _SmsLease
    event: int
    revision: int
    rows: tuple

    def __repr__(self):
        return '<private capture>'


def _sms_uint(value, low=1):
    return type(value) is int and low <= value < 2**64 - 1


# Offline adapter for *completed*, body-free synthetic deliveries only.
# No live RX producer exists. Never reinterpret raw captures, control
# records, the primary spool or the unlock selection as SMS arrivals.
class _Sms2Complete(NamedTuple):
    lease: _SmsLease
    ordinal: int


# Host qualification only. No ingress, decoding or transport is enabled.
# Tokens below are immutable object identities, never message or subscriber data.
class _SmsOrigin(NamedTuple):
    run_ns: int
    epoch: int
    boundary: int
    card_event: int
    count: int
    owner_epoch: int
    channel: int


class _SmsArrival(NamedTuple):
    token: object
    lease: _SmsLease
    owner_epoch: int
    series: object      # independent membership witness, not a UDH reference
    equivalent: object  # canonical exact-PDU equivalence, not the arrival number


class _SmsPart(NamedTuple):
    token: object
    lease: _SmsLease
    owner_epoch: int
    sender: object      # synthetic sender equality only
    group: object       # D3 (ref, total, index) or None
    part_format: tuple  # D3 (pid, dcs, ports)


class _SmsReceipt(NamedTuple):
    capture: _SmsCapture
    leases: tuple       # both current leases, in 193/195 order
    owner_epoch: int
    markers: tuple      # d17_sms_origin_read, None only on a proven empty lane
    arrivals: tuple     # independent, immutable, ordered receipt per indication
    decoded: tuple      # the source's exact immutable, metadata-only part tuple
    deliveries: tuple   # two tuples of ordered canonical occurrence tokens
    mask: int           # current lanes. leases are immutable historical anchors


def _sms_group(sender, group, part_format):
    return sender, *group[:2], part_format


def _sms_ordered(got, total):
    return [got[i] for i in sorted(got)] if len(got) >= total else None


def _sms_check(condition):
    if not condition:
        raise ValueError('Unconfirmed incoming SMS evidence')


def _sms_confirm(inbox, batch):
    """Match both lanes at the existing incoming boundary. Never guess a lane."""
    source, authority = inbox.source, inbox.authority
    proof = authority.receipt(2)
    _sms_check(type(proof) is _SmsReceipt and proof.capture is batch
               and _sms_uint(proof.owner_epoch) and proof.owner_epoch <= 0xffffffff
               and type(proof.leases) is tuple and len(proof.leases) == 2
               and proof.leases[1] is inbox.lease and source.owners() is proof.leases
               and type(proof.markers) is tuple and len(proof.markers) == 2
               and type(proof.arrivals) is tuple and type(proof.decoded) is tuple
               and len(proof.arrivals) == len(proof.decoded) <= 2 * 16 * 255
               and source.parts() is proof.decoded
               and type(proof.mask) is int and proof.mask in (1,2,3)
               and type(proof.deliveries) is tuple and len(proof.deliveries) == 2)
    if inbox.secondary_only:
        _sms_check(proof.mask == 2 and proof.leases[0] is None
                   and not proof.deliveries[0] and proof.markers[0] is None
                   and inbox.authority.baseline() == inbox.floor
                   and len(proof.arrivals) + inbox.floor <= 16)
    for o, ch in zip(proof.leases, (193, 195)):
        if inbox.secondary_only and ch == 193:
            continue
        _sms_check(type(o) is _SmsLease and all(map(_sms_uint, o)) and o.channel == ch
                   and o.run_ns == inbox.lease.run_ns and o.epoch <= o.boundary <= o.first)
    old = getattr(inbox, '_receipt', None)
    if old is None:
        _sms_check(proof.mask==inbox.mask and batch.revision==1 and not proof.arrivals and not batch.rows)
    elif proof is not old:
        prior=tuple(i for i,a in enumerate(old.arrivals)
                    if proof.mask & (1 if a.lease is old.leases[0] else 2))
        _sms_check(proof.leases is old.leases and proof.owner_epoch==old.owner_epoch
                   and proof.mask & old.mask==proof.mask and batch.revision==old.capture.revision+1
                   and len(proof.arrivals)>=len(prior)
                   and (old.mask!=proof.mask or len(proof.arrivals)>len(prior))
                   and all(old.arrivals[k] is proof.arrivals[i] and old.decoded[k] is proof.decoded[i]
                           for i,k in enumerate(prior)))
    if proof is not old:
        grouped, series, membership, copies, seen = {}, {}, {}, {}, set()
        done, counts = ([], []), [0, 0]
        for a, p in zip(proof.arrivals, proof.decoded):
            _sms_check(type(a) is _SmsArrival and type(p) is _SmsPart
                       and a.token is p.token and a.lease is p.lease
                       and _sms_uint(a.owner_epoch) and _sms_uint(p.owner_epoch)
                       and a.owner_epoch == p.owner_epoch == proof.owner_epoch
                       and all(type(v) is object for v in (a.token, a.series, a.equivalent, p.sender))
                       and a.token not in seen)
            seen.add(a.token)
            lane = 1 if a.lease is proof.leases[1] else 0
            _sms_check(a.lease is proof.leases[lane] and proof.mask & (1<<lane))
            counts[lane] += 1
            fmt = p.part_format
            _sms_check(type(fmt) is tuple and len(fmt) == 3 and _sms_uint(fmt[0], 0)
                       and fmt[0] <= 255 and type(fmt[1]) is int and fmt[1] in (0, 8)
                       and type(fmt[2]) is tuple and not fmt[2])
            if p.group is None:
                total = index = 1
                key = (a.lease, p.sender, None, a.equivalent, fmt)
            else:
                _sms_check(type(p.group) is tuple and len(p.group) == 3
                           and all(type(v) is int for v in p.group))
                ref, total, index = p.group
                _sms_check((0 <= ref <= 255 or 0x10000 <= ref <= 0x1ffff)
                           and 1 <= index <= total <= 255)
                key = (a.lease, *_sms_group(p.sender, p.group, fmt))
            # A reused reference, conflicting part or crossed receipt fails
            # the entire cut before any completion becomes observable.
            _sms_check(series.setdefault(key, a.series) is a.series
                       and membership.setdefault(a.series, key) == key
                       and copies.setdefault((a.lease, a.equivalent), (key, index)) == (key, index))
            got = grouped.setdefault(key, {})
            if index in got:
                _sms_check(got[index].equivalent is a.equivalent)
                continue
            got[index] = a
            ordered = _sms_ordered(got, total)
            if ordered is not None:
                done[lane].append(tuple(x.token for x in ordered))
        for lane, o in enumerate(proof.leases):
            marker, sealed = proof.markers[lane], proof.deliveries[lane]
            if counts[lane]:
                _sms_check(type(marker) is _SmsOrigin and all(map(_sms_uint, marker))
                           and marker.channel == o.channel and marker.owner_epoch == proof.owner_epoch
                           and marker[:4] == o[1:] and marker.count == counts[lane] + inbox.floor)
            else:
                _sms_check(marker is None)
            _sms_check(type(sealed) is tuple and len(sealed) == len(done[lane]) <= 16)
            for record, tokens in zip(sealed, done[lane]):
                _sms_check(type(record) is tuple and len(record) == len(tokens)
                           and all(x is y for x, y in zip(record, tokens)))
        _sms_check(len(batch.rows) == len(done[1])
                   and all(type(r) is _Sms2Complete and r.lease is inbox.lease
                           and _sms_uint(r.ordinal) and r.ordinal == k
                           for k, r in enumerate(batch.rows, 1)))
    _sms_check(source.parts() is proof.decoded and source.owners() is proof.leases
               and authority.receipt(2) is proof and authority.completed(2) is batch)
    return proof


# Explicit PC fixture only. Binding precedes decoding and object creation.
class _SmsUnit(NamedTuple):
    token: object
    origin: _SmsOrigin
    ticket: int
    packet: bytes

    def __repr__(self):
        return '<private incoming unit>'


class _SmsTransfer(NamedTuple):
    receipt: _SmsReceipt
    units: tuple

    def __repr__(self):
        return '<private incoming cut>'


def _sms_materialize(inbox, transfer):
    """Feed the ordinary D3 decoder only immutable matched incoming units."""
    _sms_check(type(transfer) is _SmsTransfer and transfer.receipt is inbox._receipt
               and inbox.authority.matches(transfer) is True)
    proof = transfer.receipt
    _sms_check(type(transfer.units) is tuple
               and len(transfer.units) == len(proof.arrivals) == len(proof.decoded))
    old = inbox.transfer
    if old is not None:
        kept=tuple(u for a,u in zip(old.receipt.arrivals,old.units)
                   if proof.mask & (1 if a.lease is old.receipt.leases[0] else 2))
        _sms_check(len(transfer.units)>=len(kept) and
                   all(x is y for x,y in zip(transfer.units,kept)))
    decoded, equivalents, counts, last = {}, {}, [0, 0], None
    for unit, arrival, part in zip(transfer.units, proof.arrivals, proof.decoded):
        _sms_check(type(unit) is _SmsUnit and unit.token is arrival.token is part.token
                   and unit.token not in decoded and _sms_uint(unit.ticket)
                   and (last is None or unit.ticket == last + 1
                        or inbox.authority.excluded(last,unit.ticket,proof.mask) is True))
        last = unit.ticket
        origin, packet = unit.origin, unit.packet
        lane = int(arrival.lease is proof.leases[1])
        o = proof.leases[lane]
        counts[lane] += 1
        _sms_check(type(origin) is _SmsOrigin and all(map(_sms_uint, origin))
                   and arrival.lease is o is part.lease and origin.channel == o.channel
                   and origin[:4] == o[1:] and origin.owner_epoch == proof.owner_epoch
                   and origin.count == counts[lane] + inbox.floor
                   and type(packet) is bytes and 8 <= len(packet) <= 261
                   and packet[:5] == bytes((2, 1, 0, 0, 0)) and packet[5] + 6 == len(packet))
        _sms_check(equivalents.setdefault((o, arrival.equivalent), packet) == packet)
        m = a22x_sms.decode(packet)
        if inbox.secondary_only:
            # A2S1 v1 has no independent multipart family witness.
            _sms_check(lane == 1 and m.get('group') is None and packet[7+packet[6]] & 0x43 == 0)
        _sms_check(m['kind'] == 'SMS' and m['sender']
                   and inbox.authority.sender(m['sender']) is part.sender
                   and m['group'] == part.group and m['part_format'] == part.part_format
                   and type(m['text']) is str and '\0' not in m['text'])
        decoded[unit.token] = (lane, m)
    pending = []
    for lane, deliveries in enumerate(proof.deliveries):
        if not proof.mask & (1<<lane):
            _sms_check(not deliveries)
            continue
        before = old.receipt.deliveries[lane] if old else ()
        _sms_check(deliveries[:len(before)] == before)
        for group in deliveries[len(before):]:
            _sms_check(group and all(decoded[t][0] == lane for t in group))
            parts = [decoded[t][1] for t in group]
            first = parts[0]
            if first['group'] is None:
                _sms_check(len(parts) == 1)
            else:
                key = _sms_group(first['sender'], first['group'], first['part_format'])
                _sms_check(len(parts) == key[2] and all(
                    m['group'] and _sms_group(m['sender'], m['group'], m['part_format']) == key
                    and m['group'][2] == k for k, m in enumerate(parts, 1)))
            props = inbox.d.sms_received((), first, ''.join(m['text'] for m in parts), paired=inbox)
            pending.append((lane, props))
    return pending


def _sms_settings(slot):
    return type(slot) is SettingsSlot2 or type(slot) is globals().get('AutomaticCard')


def _sms_line(d):
    # Recognize the two prior unwrapped types and this exact automatic
    # controller only. A stale card, an unrelated wrapper or a second
    # daemon cannot borrow a confirmed generation.
    owner = getattr(d, 'sim2', None)
    if type(owner) in (LocalSlot2, SettingsSlot2):
        return owner
    if (type(owner) is not globals().get('AutomaticSecond') or owner.owner is not d
            or owner.flight is not None or not owner.awake()):
        return None
    line = owner.line
    if (type(line) is not AutomaticCard or owner.line_type is not AutomaticCard
            or line.bus is not d.bus or line.contact is not d.bus
            or line.closed or line.interrupted or line.dormant is not None
            or line.last is None or owner.last is None or not line.objects):
        return None
    key = line.witness(line.last)
    if (key != line.ready_key or key != owner.candidate or key[:2] != owner.fence
            or key != owner.probe.witness(owner.last)
            or not slot2_follows(owner.last, line.last)):
        return None
    return line


def _sms_selected(slot, event, bus):
    # LocalSlot2.selection is an initial anchor. SettingsSlot2 records a
    # later READY key only after its own confirmed one-card transition.
    key = slot.witness(event)
    if type(slot) is LocalSlot2:
        return key == slot.selection
    if (not _sms_settings(slot) or slot.closed or slot.contact is not bus
            or slot.ready_key != key or type(slot.selection) is not tuple
            or len(slot.selection) != 3 or not all(map(_sms_uint, slot.selection))):
        return False
    if key == slot.selection:
        return True
    run, epoch, first = slot.selection
    return (slot.spent is True and key[0] == run and key[1] == epoch + 1 and
            key[2] == event.boundary and key[2] > first)


class _Sms2Inbox:
    messaging = I + '.Modem.Messaging'
    sms = I + '.Sms'

    @staticmethod
    def attach(d, source, authority, *, secondary_only=False, store=None):
        # A local fixture must explicitly supply two independent objects.
        # Nothing in main, D-Bus, the environment or the file spool enables it.
        # n074's original inbox is primary-only. Keep its D3 path until an
        # independently verified, empty paired source can take ownership.
        # After that transition never re-interpret a spool on source loss.
        slot = _sms_line(d)
        if (globals().get('_HOME_MAIN') is not None or hasattr(d, '_home_grant')
                or slot is None or store is None and type(slot) not in (LocalSlot2, SettingsSlot2)
                or not callable(getattr(d, '_sms_pair_generation', None))
                or type(secondary_only) is not bool
                or store is not None and (not secondary_only or not _sms_settings(slot)
                      or store.source is not source or store.authority is not authority)
                or secondary_only and getattr(d, '_sms_pair_required', False)
                or not secondary_only and not callable(getattr(d, '_sms_primary_witness', None))
                or getattr(d, '_sms2', None) is not None or getattr(slot, '_sms2', None) is not None
                or source is authority or source is None or authority is None):
            return False
        inbox = _Sms2Inbox()
        inbox.d, inbox.slot, inbox.bus = d, slot, d.bus
        inbox.binding = d.sim2
        inbox.source, inbox.authority = source, authority
        inbox.capture = inbox.handle = inbox.subscription = None
        inbox.published = False
        inbox.secondary_only = secondary_only
        inbox.store = store
        inbox.slot_leaving = False
        inbox.running, inbox.mask = True, 2 if secondary_only else 3
        inbox.floor = 0
        inbox.updating = False
        inbox.transfer = None
        inbox.paths, inbox.primary, inbox.values, inbox.deleted = {}, {}, {}, set()
        inbox.busy = False
        try:
            # The primary legacy inventory carries no immutable C origin.
            # Never merge it into the paired baseline or delete it on refusal.
            if secondary_only:
                # This source may publish only 195. Its original 193 records
                # stay exclusively with the existing primary D3 reader.
                inbox.floor = authority.baseline()
                _sms_check(_sms_uint(inbox.floor, 0) and inbox.floor <= 16)
            elif d.sms or PROPS[MODEM][inbox.messaging]['Messages'].unpack():
                return False
            inbox.lease, event = source.owner()
            o, old = inbox.lease, getattr(d, '_sms2_floor', None)
            if (type(o) is not _SmsLease or not all(map(_sms_uint, o)) or o.channel != 195
                    or not _sms_uint(event) or not o.epoch <= o.boundary <= o.first == event
                    or old is not None and not (o.run_ns > old.run_ns or
                        o.run_ns == old.run_ns and o.epoch > old.epoch and o.boundary > old.first)):
                return False
            slot._sms2 = d._sms2 = inbox
            batch = inbox.snapshot()
            if batch is None or batch.rows:
                inbox.close()
                return False
            bus = inbox.bus
            inbox.subscription = bus.signal_subscribe(_NM_DBUS, _NM_DBUS, 'NameOwnerChanged',
                    '/org/freedesktop/DBus', I, Gio.DBusSignalFlags.NONE, inbox.owner_changed)
            reply = bus.call_sync(_NM_DBUS, '/org/freedesktop/DBus', _NM_DBUS, 'GetNameOwner',
                    V('(s)', (I,)), GLib.VariantType.new('(s)'), Gio.DBusCallFlags.NO_AUTO_START, 700, None)
            if not inbox.subscription or reply.unpack() != (bus.get_unique_name(),):
                inbox.close()
                return False
            if not secondary_only:
                _sms_check(not d.sms and not PROPS[MODEM][inbox.messaging]['Messages'].unpack())
            inbox.capture = batch
            inbox.transfer = source.delivery(inbox._receipt)
            _sms_check(type(inbox.transfer) is _SmsTransfer and not inbox.transfer.units
                       and inbox.transfer.receipt is inbox._receipt
                       and authority.matches(inbox.transfer) is True)
            # Export only List, dismissal of a local object and incoming signals.
            body = ('<method name="List"><arg type="ao" direction="out"/></method>'
                    '<method name="Delete"><arg type="o" direction="in"/></method>'
                    '<signal name="Added"><arg type="o"/><arg type="b"/></signal>'
                    '<signal name="Deleted"><arg type="o"/></signal>')
            inbox.handle = inbox.register(MODEM2, inbox.messaging, inbox.props(), body)
            inbox._confirmed(batch, inbox.transfer)
            if not secondary_only:
                _sms_check(not d.sms and not PROPS[MODEM][inbox.messaging]['Messages'].unpack())
            if store is not None:
                store.enroll(inbox, batch, inbox.transfer)
                inbox._confirmed(batch, inbox.transfer)
            # The first externally visible publication commits the mode.
            # Latch before emitting so ambiguous bus failure cannot reopen D3.
            if not secondary_only:
                d._sms_pair_required = True
            d._sms2_floor = o
            inbox.bus.emit_signal(None, ROOT, DBUS_OM, 'InterfacesAdded',
                    V('(oa{sa{sv}})', (MODEM2, {inbox.messaging: inbox.props()})))
            inbox.published = True
            return True
        except Exception:
            inbox.close()
            return False

    def owner_changed(self, bus, sender, path, iface, signal, args):
        if bus is self.bus and sender == _NM_DBUS and args.get_type_string() == '(sss)':
            name, old, new = args.unpack()
            if name == I and old and old != new:
                self.close()

    def snapshot(self):
        if self.busy:
            return None
        self.busy = True
        try:
            s, d, o = self.slot, self.d, self.lease
            current = self.source.committed
            owner, event = self.source.owner()
            batch = self.authority.completed(2)
            if (owner is not o or not _sms_uint(event) or event != o.first
                    or type(batch) is not _SmsCapture or batch.source is not self.source
                    or batch.lease is not o or not _sms_uint(batch.revision)
                    or not _sms_uint(batch.event) or batch.event != event
                    or type(batch.rows) is not tuple or len(batch.rows) > 16
                    or self.source.completed() is not batch.rows
                    or self.authority.completed(2) is not batch):
                return None
            receipt = _sms_confirm(self, batch)
            if (self.authority.receipt(2) is not receipt or self.source.parts() is not receipt.decoded
                    or self.source.owners() is not receipt.leases
                    or self.authority.completed(2) is not batch or self.source.completed() is not batch.rows):
                return None
            again, now = self.source.owner()
            e = s.last
            # The fixture producer replaces this immutable tuple on any
            # owner, receipt or decoded-prefix change. Never join separate
            # samples of the same counters to manufacture the tuple.
            if (type(current) is not tuple or len(current) != 4
                    or current[0] is not o or current[1] is not receipt.leases
                    or current[2] is not receipt.decoded or current[3] is not batch.rows):
                return None

            def still_current():
                # This private adapter requires a separate schedule witness
                # even if SIM2 has already been retired. No default witness.
                shared=d._sms_pair_generation()
                if type(shared) is not tuple or not all(map(_sms_uint,shared)): return False
                if receipt.mask & 1:
                    first=d._sms_primary_witness()
                    if type(first) is not _SmsLease or not all(map(_sms_uint,first)): return False
                if (again is not o or not _sms_uint(now) or now != event
                        or globals().get('_HOME_MAIN') is not None or hasattr(d, '_home_grant')
                        or d._sms2 is not self or not d.owns_bus_name or self.bus is not d.bus
                        or self.bus.is_closed()
                        or shared != (o.run_ns,receipt.owner_epoch)):
                    return False
                if receipt.mask & 1 and (not d.present or PROPS[MODEM][MM_MODEM]['Sim'].unpack()!=SIM
                        or not PROPS[SIM][MM_SIM]['Active'].unpack()
                        or first!=receipt.leases[0]):
                    return False
                if receipt.mask & 2 and (self.slot_leaving or s.last is not e or s._sms2 is not self
                        or d.sim2 is not self.binding or _sms_line(d) is not s
                        or s.bus is not self.bus or s.interrupted or not s.objects
                        or e is None or s.previous is None or s.previous.status!='READY'
                        or e.sample.status!='READY' or not _sms_selected(s, e, self.bus)
                        or (e.run_ns,e.sample.epoch,e.boundary,e.card_event)!=o[1:]
                        or s.generation!=(o.run_ns//1000000 & 0xffffffff)
                        or not (any(state in (2,6) for state in (s.previous.cs,s.previous.ps))
                            or self.store is not None and self.store.restored_registration(e))
                        or not s.objects[SIM2][MM_SIM]['Active'].unpack()
                        or s.objects[MODEM2][MM_MODEM]['Sim'].unpack()!=SIM2):
                    return False
                return self.source.committed is current and self.authority.committed is receipt

            if not still_current(): return None
            if receipt.mask & 2:
                live=s.crosscheck(s.generation)
                if (live is None or not slot2_follows(e,live) or s.witness(live)!=s.witness(e)
                        or live.sample.status!='READY' or not (
                            live.cs_event>s.since and live.sample.cs in (2,6) or
                            live.ps_event>s.since and live.sample.ps in (2,6) or
                            self.store is not None and self.store.restored_registration(live))):
                    return None
            previous=self.capture
            if previous is not None and batch is not previous:
                if batch.revision!=previous.revision+1:
                    return None
                if receipt.mask & 2 and (len(batch.rows)<len(previous.rows)
                        or any(a is not b for a,b in zip(previous.rows,batch.rows))):
                    return None
                if not receipt.mask & 2 and batch.rows:
                    return None

            unique = {}
            for row in batch.rows:
                if (type(row) is not _Sms2Complete or row.lease is not o
                        or not _sms_uint(row.ordinal) or unique.setdefault(row.ordinal, row) is not row
                        or row.ordinal > len(unique)):
                    return None
            # The passive slot crosscheck can itself overlap a handoff.
            if not still_current():
                return None
            self._receipt = receipt
            return batch
        except Exception:
            return None
        finally:
            self.busy = False

    def _confirmed(self, batch, transfer):
        _sms_check(self.running and (self.handle or not self.mask & 2) and self.snapshot() is batch
                   and type(transfer) is _SmsTransfer and transfer.receipt is self._receipt
                   and self.source.delivery(self._receipt) is transfer
                   and self.authority.matches(transfer) is True)

    def valid(self):
        if self.updating:
            return False
        try:
            if not self.running: return False
            self.refresh()
            return self.running
        except Exception:
            self.close()
            return False

    def dismiss_primary(self, target):
        _sms_check(self.valid() and target in self.primary
                   and self.d.sms.get(target, {}).get('inbox') is self)
        self.bus.unregister_object(self.primary.pop(target))
        self.values.pop(target, None)
        self.d.sms.pop(target)
        self.d.sms_list()
        self.d.emit(MODEM, self.messaging, 'Deleted', V('(o)', (target,)))

    def _retire(self,mask):
        removed=self.mask & ~mask
        self.mask=mask
        if removed & 1:
            targets=tuple(self.primary)
            for path in targets:
                _sms_check(self.d.sms.get(path,{}).get('inbox') is self)
                self.bus.unregister_object(self.primary[path])
                self.values.pop(path)
                self.d.sms.pop(path)
            self.primary.clear()
            self.d.sms_list()
            for path in targets:
                self.d.emit(MODEM,self.messaging,'Deleted',V('(o)',(path,)))
        if removed & 2:
            targets=tuple(self.paths)
            for path in targets:
                self.bus.unregister_object(self.paths[path])
                self.values.pop(path)
            self.paths.clear()
            self.deleted.clear()
            if targets:
                self.changed()
                for path in targets:
                    self.d.emit(MODEM2,self.messaging,'Deleted',V('(o)',(path,)))
            self.bus.unregister_object(self.handle)
            self.handle=None
            if getattr(self.slot,'_sms2',None) is self:
                self.slot._sms2=None
            if self.published:
                self.bus.emit_signal(None,ROOT,DBUS_OM,'InterfacesRemoved',
                                     V('(oas)',(MODEM2,[self.messaging])))
                self.published=False

    def refresh(self):
        if self.updating or not self.running: return
        self.updating=True
        try:
            # At most two supersessions of an unexposed cut. No reader
            # rewind, re-send or second publication on the old view.
            for _ in range(3):
                if self._one_cut(): return
            self.close()
        finally:
            self.updating=False

    def _one_cut(self):
        staged=[]
        started=False
        prior=self._receipt
        mark=None
        try:
            mark=self.source.checkpoint()
            self.source.receive()
            batch=self.snapshot()
            _sms_check(batch is not None)
            transfer=self.source.delivery(self._receipt)
            self._confirmed(batch,transfer)
            if batch is self.capture:
                _sms_check(transfer is self.transfer)
                if self.store is not None:
                    self.store.keep(self, batch, transfer)
                return True
            pending=_sms_materialize(self,transfer)
            self._confirmed(batch,transfer)
            if self.store is not None:
                pending = self.store.prepare(self, batch, transfer, pending)
                self._confirmed(batch, transfer)
            for lane,props in pending:
                if self.store is None:
                    self.d.n+=1
                    path='%s/SMS/%d' % (ROOT,self.d.n)
                else:
                    _sms_check(lane == 1)
                    path = self.store.path_for(props)
                _sms_check(path not in self.values and path not in self.d.sms)
                handle=self.register(path,self.sms,props)
                staged.append((lane,path,props,handle))
                self._confirmed(batch,transfer)
            self._confirmed(batch,transfer)
            if self.store is not None:
                notify = self.store.reserve(self, batch, transfer, staged)
                self._confirmed(batch, transfer)
            started=True
            added=[]
            for lane,path,props,handle in staged:
                self.values[path]=props
                if lane==1:
                    self.paths[path]=handle
                else:
                    self.primary[path]=handle
                    self.d.sms[path]={'files':(),'inbox':self}
                added.append((lane,path))
            staged.clear()
            self.capture,self.transfer=batch,transfer
            self._retire(transfer.receipt.mask)
            if any(not lane for lane,_ in added):
                self._confirmed(batch,transfer)
                self.d.sms_list()
            if any(lane for lane,_ in added):
                self._confirmed(batch,transfer)
                self.changed()
            for lane,path in added:
                if self.store is not None and path not in notify:
                    continue
                self._confirmed(batch,transfer)
                self.d.emit(MODEM2 if lane else MODEM,self.messaging,'Added',V('(ob)',(path,True)))
            return True
        except Exception:
            for _,_,_,handle in staged:
                try: self.bus.unregister_object(handle)
                except (GLib.Error,RuntimeError): pass
            if not started and self.running and mark is not None and self.source.restore(mark):
                self._receipt=prior
                return False
            self.close()
            return True

    def register(self, path, interface, props, body=''):
        xml = body + ''.join('<property name="%s" type="%s" access="read"/>' %
                            (k, v.get_type_string()) for k, v in props.items())
        handle = self.bus.register_object(path, info(interface, xml), self.call, self.get, None)
        if not handle:
            raise RuntimeError('No secondary inbox')
        return handle

    def props(self):
        return {'Messages': V('ao', list(self.paths)), 'DefaultStorage': V('u', 2),
                'SupportedStorages': V('au', [2])}

    def get(self, bus, sender, path, iface, name):
        if bus is self.bus and self.valid():
            if path == MODEM2 and iface == self.messaging and self.mask & 2:
                return self.props().get(name)
            if path in self.values and iface == self.sms:
                return self.values[path].get(name)
        return None

    def changed(self):
        self.bus.emit_signal(None, MODEM2, DBUS_PROPS, 'PropertiesChanged',
                    V('(sa{sv}as)', (self.messaging, {'Messages': V('ao', list(self.paths))}, [])))

    def call(self, bus, sender, path, iface, method, args, inv):
        if bus is not self.bus or path != MODEM2 or iface != self.messaging or not self.valid() or not self.mask & 2:
            return inv.return_dbus_error(I + '.Error.Core.WrongState', 'Secondary inbox unavailable')
        if method == 'List':
            return inv.return_value(V('(ao)', (list(self.paths),)))
        if method == 'Delete':
            target, = args.unpack()
            if target in self.deleted:
                return inv.return_value(None)
            if target in self.paths:
                if self.store is not None:
                    try:
                        self.store.dismiss(self, target)
                    except Exception:
                        self.close()
                        return inv.return_dbus_error(I + '.Error.Core.WrongState', 'Secondary inbox unavailable')
                self.bus.unregister_object(self.paths.pop(target))
                self.values.pop(target, None)
                self.deleted.add(target)
                self.changed()
                self.bus.emit_signal(None, MODEM2, iface, 'Deleted', V('(o)', (target,)))
                return inv.return_value(None)
        inv.return_dbus_error(I + '.Error.Core.InvalidArgs', 'Unknown secondary object')

    def close(self):
        self.running,self.mask=False,0
        handle, self.handle = self.handle, None
        if self.subscription:
            self.bus.signal_unsubscribe(self.subscription)
            self.subscription = None
        if getattr(self.d, '_sms2', None) is self:
            self.d._sms2 = None
        if getattr(self.slot, '_sms2', None) is self:
            self.slot._sms2 = None
        removed = []
        for path in self.primary:
            if self.d.sms.get(path, {}).get('inbox') is self:
                self.d.sms.pop(path)
                removed.append(path)
        for registration in list(self.paths.values()) + list(self.primary.values()) + [handle]:
            if registration:
                try:
                    self.bus.unregister_object(registration)
                except (GLib.Error, RuntimeError):
                    pass
        self.paths.clear()
        self.primary.clear()
        self.values.clear()
        self.transfer = self._receipt = self.capture = None
        if self.store is not None:
            self.store.shutdown()
        if removed:
            try:
                self.d.sms_list()
                if not self.bus.is_closed():
                    for path in removed:
                        self.d.emit(MODEM, self.messaging, 'Deleted', V('(o)', (path,)))
            except (GLib.Error, RuntimeError):
                pass
        if handle and self.published and not self.bus.is_closed():
            try:
                self.bus.emit_signal(None, ROOT, DBUS_OM, 'InterfacesRemoved',
                                     V('(oas)', (MODEM2, [self.messaging])))
            except GLib.Error:
                pass


# 1E (A22X_SIM2_NMDEV=1). GNOME Settings 48 binds its mobile-data controls to one
# NetworkManager modem device per SIM, found by the MM modem's PrimaryPort, and to the
# NM profile whose gsm.sim-id equals that modem's Sim.SimIdentifier (cc-wwan-data.c).
# The hardware still has one data netdev (IFACE) and one data SIM (the module's lane).
# - Both modems get NM device names that are not netdevs. NM 1.52 drops any other modem
#   device whose name equals a device's new data interface (nm-manager.c,
#   device_ip_iface_changed), so Modem/0 cannot keep IFACE once Modem/1 uses it too.
# - SIM identifiers are slot pseudonyms. Nothing reads an ICCID, and none goes to NM,
#   D-Bus or a log. The NM profiles' APNs are not used: the module opens the session.
# - Only the modem of the current lane may publish a bearer. The other modem's Connect
#   fails with WrongState and never changes the choice of data SIM.
# - The choice is GNOME's: route metric 1040 on exactly one SIM's profile -> DATA_SIM_FILE.
NMDEV_PORTS = ('a22x-sim1', 'a22x-sim2')      # MM PrimaryPort = NM device name; not netdevs
NMDEV_SIM_IDS = ('a22x-slot1', 'a22x-slot2')  # MM Sim.SimIdentifier = NM gsm.sim-id
BEARER2 = ROOT + '/Bearer/2'                   # Bearer/1 belongs to the MMS bridge
GCC_METRIC_HIGH = 1040                         # cc-wwan-data.c CC_WWAN_ROUTE_PRIORITY_HIGH
MM_ENABLED = 6                                 # MM_MODEM_STATE_ENABLED


class DataSimRefused(RuntimeError):
    pass


# MMBearerRoamingAllowance. The transport distinguishes home and roaming,
# without a separate partner indicator. An explicit restriction belongs to
# one activation and its SIM generation, never to the next card in the slot.
DATA_HOME, DATA_AWAY, DATA_ANY = 1, 6, 7


def connection_options(args):
    values = args.get_child_value(0)
    seen = set()
    selection = None
    family = 0
    for i in range(values.n_children()):
        pair = values.get_child_value(i)
        name = pair.get_child_value(0).get_string()
        if name in seen:
            raise PerSimRefused('InvalidArgs', 'Duplicate connection property')
        seen.add(name)
        if name == 'ip-type':
            item = pair.get_child_value(1).get_variant()
            if item.get_type_string() != 'u':
                raise PerSimRefused('InvalidArgs', 'Invalid ip-type')
            family = item.unpack()
            if family == 8:
                raise PerSimRefused('Unsupported', 'Non-IP bearers are unavailable')
            if family not in (0, IP4, IP6, IP_DUAL, IP_ANY):
                raise PerSimRefused('InvalidArgs', 'Invalid IP family')
            continue
        if name not in ('allow-roaming', 'roaming-allowance'):
            continue
        item = pair.get_child_value(1).get_variant()
        if selection is not None or item.get_type_string() != ('b' if name == 'allow-roaming' else 'u'):
            raise PerSimRefused('InvalidArgs', 'Invalid or ambiguous roaming policy')
        if name == 'allow-roaming':
            selection = DATA_ANY if item.unpack() else DATA_HOME
        else:
            selection = item.unpack()
            if selection & ~DATA_ANY:
                raise PerSimRefused('InvalidArgs', 'Unknown roaming allowance')
            if (selection & DATA_AWAY) not in (0, DATA_AWAY):
                raise PerSimRefused('Unsupported', 'Partner-specific roaming is unavailable')
    return selection or DATA_ANY, family


def data_grant(d, lane, requested, previous=None):
    """Recheck public and current packet registration before handing addresses to a client."""
    permission = requested & (previous[0] if previous else DATA_ANY)
    if permission == DATA_ANY:
        return None
    try:
        witness = d.persim.card_now(lane) if d.persim is not None else None
        if not witness or (previous and (previous[1] is not witness[0] if lane else previous[1] != witness[0])):
            raise DataSimRefused('card changed')
        if lane:
            network = d.sim2.objects[MODEM2][MM_3GPP]
            code = witness[1].sample.ps
        else:
            network = PROPS[MODEM][MM_3GPP]
            fields = {}
            for word in _read_text(STATE).split():
                key, _, value = word.partition('=')
                if key in ('registered', 'state', 'finished', 'stop', 'blocked', 'error'):
                    if key in fields:
                        raise DataSimRefused('ambiguous registration')
                    fields[key] = int(value, 0)
            if fields['registered'] <= 0 or any(fields[k] for k in ('finished', 'stop', 'blocked', 'error')):
                raise DataSimRefused('no current registration')
            code = fields['state']
        advertised = network['RegistrationState'].unpack()
        if not (code == 2 and advertised in (1, 9) and permission & DATA_HOME or
                code == 6 and advertised in (5, 10) and permission & DATA_AWAY):
            raise DataSimRefused('registration conflicts with roaming policy')
        return permission, witness[0]
    except (OSError, KeyError, ValueError, TypeError, AttributeError, IndexError):
        raise DataSimRefused('registration unavailable') from None


def data_choice():
    """Return a zero-based lane. Only a genuinely absent setting defaults to SIM1."""
    try:
        value = _read_text(DATA_SIM_FILE).strip()
    except FileNotFoundError:
        return 0
    except (OSError, UnicodeError, TypeError):
        return None
    return {'1': 0, '2': 1}.get(value)


def data_owner(lane):
    """A session opened by the module during attach does not authorize an NM bearer."""
    if lane is None or lane['want'] or lane['phase'] != 5 or lane['step'] != 0:
        return None
    selected = data_choice()
    return selected if selected == lane['lane'] else None


def _nm_choice(ids):
    """GNOME's data SIM from the NM profiles bound to ids: ('1'|'2'|None, (data1, data2), (path1, path2)).

    Read-only. The choice needs metric 1040 on exactly one SIM's profiles; the transient
    state between GNOME's two saves (both 1050) is no choice. Every profile used is read
    again at the end: an edit during the read makes the snapshot incomplete."""
    owner = (yield _NM_OWNER).get_string()
    _nm_need(owner.startswith(':'))
    paths = (yield owner, _NM_ROOT + '/Settings', _NM + '.Settings', 'ListConnections', None, '(ao)').unpack()
    _nm_need(len(paths) <= 256 and len(set(paths)) == len(paths))
    used, high, enabled, bound = [], [False, False], [None, None], [None, None]
    for path in sorted(paths):
        _nm_need(re.fullmatch(_NM_ROOT + '/Settings/[0-9]+', path))
        meta = yield _nm_values(owner, path, _NM_SETTINGS)
        version = _nm_field(meta, 'VersionId', 't')
        raw = yield owner, path, _NM_SETTINGS, 'GetSettings', None, '(a{sa{sv}})'
        sections = {}
        for i in range(raw.n_children()):
            section = raw.get_child_value(i)
            key = section.get_child_value(0).get_string()
            if key in ('connection', 'gsm', 'ipv4'):
                _nm_need(key not in sections)
                sections[key] = section.get_child_value(1)
        _nm_need('connection' in sections)
        if _nm_field(sections['connection'], 'type', 's') != 'gsm' or 'gsm' not in sections:
            continue
        sim = _nm_field(sections['gsm'], 'sim-id', 's', '')
        if sim not in ids:
            continue
        slot = ids.index(sim)
        used.append((path, version))
        auto = _nm_field(sections['connection'], 'autoconnect', 'b', True)
        enabled[slot] = bool(enabled[slot]) or auto
        if auto and bound[slot] is None:
            bound[slot] = path
        if 'ipv4' in sections and _nm_field(sections['ipv4'], 'route-metric', 'x', -1) == GCC_METRIC_HIGH:
            high[slot] = True
    for path, version in used:
        meta = yield _nm_values(owner, path, _NM_SETTINGS)
        _nm_need(_nm_field(meta, 'VersionId', 't') == version)
    _nm_need(owner == (yield _NM_OWNER).get_string())
    choice = '1' if high == [True, False] else '2' if high == [False, True] else None
    return choice, tuple(enabled), tuple(bound)


def _nm_walk(bus, operation, done, budget=5.0):
    """Drive one read-only NM generator without blocking; done(result) once, None if incomplete."""
    stop = _nm_clock() + budget

    def advance(source=None, result=None, *unused):
        try:
            reply = None
            if result is not None:
                value = bus.call_finish(result)
                if value.n_children():
                    reply = value.get_child_value(0)
            _nm_need(_nm_clock() < stop)
            owner, path, iface, method, args, reply_type = operation.send(reply)
            bus.call(owner, path, iface, method, args, GLib.VariantType.new(reply_type),
                     Gio.DBusCallFlags.NO_AUTO_START, 700, None, advance)
        except StopIteration as end:
            done(end.value)
        except (_NMRefused, _NMIncomplete, GLib.Error, OSError, TypeError, ValueError, KeyError, IndexError):
            operation.close()
            done(None)
    advance()


def _nm_preparing2(sender, objects, roaming):
    """Prove that the caller is still preparing the same SIM-bound activation."""
    _nm_need(sender == (yield _NM_OWNER).get_string())
    modem, sim = objects[MODEM2][MM_MODEM], objects[SIM2][MM_SIM]
    root = yield _nm_values(sender, _NM_ROOT, _NM)
    _nm_need(all(_nm_field(root, key, 'b') for key in ('NetworkingEnabled', 'WwanEnabled', 'WwanHardwareEnabled')))
    matches = []
    for path in _nm_paths(root, 'Devices', 'Devices'):
        dev = yield _nm_values(sender, path, _NM + '.Device')
        name, udi = _nm_field(dev, 'Interface', 's'), _nm_field(dev, 'Udi', 's')
        if name != NMDEV_PORTS[1] and udi != MODEM2:
            continue
        _nm_need(name == NMDEV_PORTS[1] and udi == MODEM2 and _nm_field(dev, 'DeviceType', 'u') == 8)
        _nm_need(_nm_field(dev, 'State', 'u') == 40 and _nm_field(dev, 'Managed', 'b')
                 and _nm_field(dev, 'Autoconnect', 'b'))
        radio = yield _nm_values(sender, path, _NM + '.Device.Modem')
        _nm_need(_nm_field(radio, 'DeviceId', 's') == modem['DeviceIdentifier'].unpack())
        matches.append((path, dev))
    _nm_need(len(matches) == 1)
    device, dev = matches[0]
    active = _nm_field(dev, 'ActiveConnection', 'o')
    _nm_need(active in _nm_paths(root, 'ActiveConnections', 'ActiveConnection'))
    item = yield _nm_values(sender, active, _NM_ACTIVE)
    _nm_need(_nm_paths(item, 'Devices', 'Devices') == (device,))
    _nm_need(_nm_field(item, 'State', 'u') == 1 and _nm_field(item, 'Type', 's') == 'gsm')
    path = _nm_field(item, 'Connection', 'o')
    _nm_need(path in _nm_paths(dev, 'AvailableConnections', 'Settings'))
    meta = yield _nm_values(sender, path, _NM_SETTINGS)
    version = _nm_field(meta, 'VersionId', 't')
    profile = yield from _nm_profile(sender, path, sim, modem, roaming != DATA_HOME, NMDEV_PORTS[1], True,
                                     network=objects[MODEM2][MM_3GPP], required_id=NMDEV_SIM_IDS[1])
    _nm_need(profile and profile.pinned and profile.enabled and profile.version == version
             and profile.uuid == _nm_field(item, 'Uuid', 's'))
    _nm_need(sender == (yield _NM_OWNER).get_string())
    return _NMLink(sender, device, profile, active)


def _nm_still_preparing(bus, link):
    """Revalidate the pinned paths after synchronous firewall/link setup, with one shared time budget."""
    deadline = _nm_clock() + 0.7

    def read(op):
        timeout = min(700, int((deadline - _nm_clock()) * 1000))
        _nm_need(timeout > 0)
        value = bus.call_sync(*op[:5], GLib.VariantType.new(op[5]), Gio.DBusCallFlags.NO_AUTO_START,
                              timeout, None)
        return value.get_child_value(0)

    try:
        root = read(_nm_values(link.owner, _NM_ROOT, _NM))
        _nm_need(all(_nm_field(root, key, 'b') for key in ('NetworkingEnabled', 'WwanEnabled', 'WwanHardwareEnabled')))
        _nm_need(link.active in _nm_paths(root, 'ActiveConnections', 'ActiveConnection'))
        version = read(_nm_values(link.owner, link.profile.path, _NM_SETTINGS))
        _nm_need(_nm_field(version, 'VersionId', 't') == link.profile.version)
        item = read(_nm_values(link.owner, link.active, _NM_ACTIVE))
        _nm_need(_nm_field(item, 'State', 'u') == 1 and _nm_field(item, 'Connection', 'o') == link.profile.path)
        _nm_need(_nm_paths(item, 'Devices', 'Devices') == (link.device,))
        dev = read(_nm_values(link.owner, link.device, _NM + '.Device'))
        _nm_need(_nm_field(dev, 'ActiveConnection', 'o') == link.active and _nm_field(dev, 'State', 'u') == 40
                 and _nm_field(dev, 'Managed', 'b') and _nm_field(dev, 'Udi', 's') == MODEM2)
        return read(_NM_OWNER).get_string() == link.owner and _nm_clock() < deadline
    except (_NMIncomplete, GLib.Error, OSError, TypeError, ValueError):
        return False


@dataclass
class _Activation:
    sender: str
    token: object
    options: tuple
    invocation: object
    deadline: float
    link: object = None
    checking: bool = True
    timer: int = 0


class Sim2Data:
    """SIM2's data plane on Modem/1 and GNOME's choice of data SIM (1E)."""
    settle = 2.0        # s from one SIM's bearer withdrawal to the other's publication
    peer_wait = 8.0     # s after a switch before an old NM device still active is disconnected
    reread = 30.0       # s: NM profiles are also read without a signal
    quiet_ms = 1500     # GNOME saves the two profiles one after the other
    data_methods = ('ListBearers', 'CreateBearer', 'DeleteBearer')

    def __init__(self, owner):
        self.owner = owner
        self.exported = None
        self.addresses = None
        self.rejoin = False
        self.withdrawn_at = [-1e9, -1e9]
        self.base_state = V('i', 0)
        self.enabled = (None, None)
        self.paths = (None, None)       # the sim-id-bound profile with «Mobile data» on, per SIM
        self.derived = self.file_choice()
        self.busy = self.again = False
        self.timer = None
        self.read_at = -1e9
        self.peer_check = None          # (lane, deadline): the old lane's NM device must end its activation
        self.refused = None
        self.pending = None
        self.first_activation = True
        PROPS[BEARER2] = {I + '.Bearer': dict(PROPS[BEARER][I + '.Bearer'])}
        modem = PROPS[MODEM][MM_MODEM]
        # Modem/0 keeps IFACE among its ports: NM still removes a stray device of that netdev.
        modem['PrimaryPort'] = V('s', NMDEV_PORTS[0])
        modem['Ports'] = V('a(su)', [(NMDEV_PORTS[0], 1), (IFACE, 2)])
        PROPS[SIM][MM_SIM]['SimIdentifier'] = V('s', NMDEV_SIM_IDS[0])

    @staticmethod
    def file_choice():
        try:
            value = _read_text(DATA_SIM_FILE).strip()
        except (OSError, UnicodeError, TypeError):
            return None
        return value if value in ('1', '2') else None

    def export(self):
        self.exported = self.owner.export(BEARER2, I + '.Bearer', XML[I + '.Bearer'])

    def connected(self):
        return PROPS[BEARER2][I + '.Bearer']['Connected'].unpack()

    def visible(self):
        line = getattr(self.owner.sim2, 'line', None)
        return bool(line is not None and line.objects and getattr(line, 'plane', None) is self)

    def _set(self, **new):
        cur, changed = PROPS[BEARER2][I + '.Bearer'], {}
        for k, v in new.items():
            if not cur[k].equal(v):
                cur[k] = changed[k] = v
        if changed and self.exported:
            self.owner.emit(BEARER2, DBUS_PROPS, 'PropertiesChanged', V('(sa{sv}as)', (I + '.Bearer', changed, [])))

    # -- Modem/1 objects (called by the SIM2 line while publishing or revising)
    def overlay(self, objects, fresh=True):
        if not objects or MODEM2 not in objects:
            return objects
        m = objects[MODEM2][MM_MODEM]
        if fresh:
            self.base_state = m['State']
        up = self.connected()
        state = self.base_state
        if state.unpack() == 0 and m['UnlockRequired'].unpack() == 1:
            # The observer shows 0 for a READY card until fresh registration evidence. NM keeps a
            # modem <= INITIALIZING unavailable, and GNOME then builds no APN list for it
            # (nm-device-modem.c is_available; cc-wwan-data.c wwan_data_update_apn_list). ENABLED
            # is the weakest state above that: no registration, technology or signal claim.
            state = V('i', MM_ENABLED)
        m.update(PrimaryPort=V('s', NMDEV_PORTS[1]), Ports=V('a(su)', [(NMDEV_PORTS[1], 1)]),
                 MaxBearers=V('u', 1), MaxActiveBearers=V('u', 1),
                 SupportedIpFamilies=PROPS[MODEM][MM_MODEM]['SupportedIpFamilies'],
                 Bearers=V('ao', [BEARER2] if up else []),
                 State=V('i', CONNECTED) if up and state.unpack() != LOCKED else state)
        objects[MODEM2][MM_MODEM + '.Simple'] = {}
        if SIM2 in objects:
            objects[SIM2][MM_SIM]['SimIdentifier'] = V('s', NMDEV_SIM_IDS[1])
        return objects

    @staticmethod
    def xml_extension(path, interface):
        if path == MODEM2 and interface == MM_MODEM:
            return ('<method name="ListBearers"><arg type="ao" direction="out"/></method>'
                    '<method name="CreateBearer"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>'
                    '<method name="DeleteBearer"><arg type="o" direction="in"/></method>')
        if path == MODEM2 and interface == MM_MODEM + '.Simple':
            return XML[MM_MODEM + '.Simple']
        return ''

    def handler(self, fallback):
        def route(bus, sender, path, iface, method, args, inv):
            if path == MODEM2 and (iface == MM_MODEM + '.Simple' or
                                   iface == MM_MODEM and method in self.data_methods):
                return self.call(bus, sender, path, iface, method, args, inv)
            return fallback(bus, sender, path, iface, method, args, inv)
        return route

    def refresh(self):
        # Re-emit Modem/1's Bearers and State now, not at the next observation.
        line = getattr(self.owner.sim2, 'line', None)
        if line is None or not line.objects or getattr(line, 'plane', None) is not self or line.bus is None:
            return
        copy = {p: {i: dict(props) for i, props in ifaces.items()} for p, ifaces in line.objects.items()}
        try:
            ReadOnlySlot2.revise(line, copy, False)
        except (GLib.Error, KeyError):
            pass

    def call(self, bus, sender, path, iface, method, args, inv):
        try:
            if method == 'GetStatus':
                inv.return_value(simple_status(self.owner.sim2.objects[MODEM2]))
            elif method == 'ListBearers':
                inv.return_value(V('(ao)', ([BEARER2] if self.connected() else [],)))
            elif method in ('CreateBearer', 'DeleteBearer'):
                if method == 'DeleteBearer' and args.unpack()[0] != BEARER2:
                    raise PerSimRefused('InvalidArgs', 'Unknown bearer')
                raise PerSimRefused('Unsupported', 'The data bearer is modem-owned')
            elif method == 'Connect':
                if self.pending is not None:
                    raise DataSimRefused('activation already pending')
                if path == MODEM2:
                    options = connection_options(args)
                    if self.prepare(bus, sender, options, inv):
                        return
                    self.connect(*options)
                else:
                    self.connect()
                inv.return_value(V('(o)', (BEARER2,)) if path == MODEM2 else None)
            elif method == 'Disconnect':
                if path == MODEM2 and args.unpack()[0] not in ('/', BEARER2):
                    inv.return_dbus_error(I + '.Error.Core.InvalidArgs', 'Unknown bearer')
                    return
                self.release()
                inv.return_value(None)
            else:
                inv.return_dbus_error(I + '.Error.Core.Unsupported', 'Not supported on this modem yet')
        except DataSimRefused:
            inv.return_dbus_error(I + '.Error.Core.WrongState', 'Data unavailable under the current SIM 2 policy')
        except PerSimRefused as e:
            inv.return_dbus_error(I + '.Error.Core.' + e.error, str(e))
        except Exception as e:
            reason = 'other'
            if method == 'Connect' and type(e) is RuntimeError:
                if e.args == ('the data session is not open yet',):
                    reason = 'data-not-ready'
                elif e.args == ('the firewall could not be set up',):
                    reason = 'firewall'
            print('SIM2 data request failed:', type(e).__name__, reason, flush=True)
            inv.return_dbus_error(I + '.Error.Core.Failed', 'Modem request failed')

    # NM starts PREPARE when the SIM appears. The first PDN can still be on
    # SIM1. Retain one original Simple.Connect, never the caller's raw options,
    # and never queue an alternative command or attempt on another modem.
    def prepare(self, bus, sender, options, inv):
        d = self.owner
        if (not self.first_activation or not sender or not sender.startswith(':') or d.bus is not bus
                or not d.persim or not d.owns_bus_name or d.blocked or not self.visible()
                or data_choice() != 1 or self.connected() or d.connected()
                or os.path.exists(SWITCH) or os.path.exists(RADIO_OFF)
                or (data_owner(d._data_lane()) == 1 and d.session
                    and time.monotonic() - self.withdrawn_at[0] >= self.settle)):
            return False
        try:
            token = d.persim.token(1)
            if token is None or not d._nm_watch_owner():
                return False
            actual = bus.call_sync(*_NM_OWNER[:5], GLib.VariantType.new('(s)'),
                                   Gio.DBusCallFlags.NO_AUTO_START, 700, None)
            if actual.unpack() != (sender,):
                return False
        except (GLib.Error, OSError, AttributeError, ValueError):
            return False
        p = self.pending = _Activation(sender, token, options, inv, _nm_clock() + 100)

        def expire():
            p.timer = 0
            if self.pending is p:
                self.cancel_prepare()
            return False

        p.timer = GLib.timeout_add_seconds(100, expire)
        self.check_prepare(p)
        return True

    def cancel_prepare(self):
        p, self.pending = self.pending, None
        if p is not None:
            if p.timer:
                GLib.source_remove(p.timer)
            if p.link is not None:
                self.owner._data_reconnect = None
            p.invocation.return_dbus_error(I + '.Error.Core.WrongState', 'Data activation no longer available')

    def live_prepare(self, p):
        d = self.owner
        try:
            return (self.pending is p and d.owns_bus_name and not d.blocked and _nm_clock() < p.deadline
                    and self.visible() and data_choice() == 1 and not d.connected() and not self.connected()
                    and not os.path.exists(SWITCH) and not os.path.exists(RADIO_OFF)
                    and PerSim.same(1, p.token, d.persim.token(1)))
        except (OSError, ValueError, AttributeError):
            return False

    def check_prepare(self, p):
        d = self.owner
        p.checking = True

        def checked(link):
            if self.pending is not p:
                return
            p.checking = False
            if link is None or not self.live_prepare(p):
                return self.cancel_prepare()
            if p.link is None:
                p.link = link
                d._data_reconnect = None
                return
            if link != p.link or not d.present or not d.session:
                return self.cancel_prepare()
            try:
                self.connect(*p.options, pending=p)
            except DataSimRefused:
                return self.cancel_prepare()
            except Exception:
                self.pending = None
                GLib.source_remove(p.timer)
                p.invocation.return_dbus_error(I + '.Error.Core.Failed', 'Data setup failed')
                return
            self.pending = d._data_reconnect = None
            GLib.source_remove(p.timer)
            p.invocation.return_value(V('(o)', (BEARER2,)))

        _nm_walk(d.bus, _nm_preparing2(p.sender, d.sim2.objects, p.options[0]), checked)

    # -- one data SIM at a time
    def refuse(self, k, why):
        if self.refused != (k, why):
            self.refused = (k, why)
            print('SIM%d data connect refused: %s' % (k + 1, why), flush=True)
        raise DataSimRefused(why)

    def require(self, k):
        """Modem k may publish a bearer only on its own, settled lane."""
        d = self.owner
        if os.path.exists(SWITCH) or os.path.exists(RADIO_OFF):
            self.refuse(k, 'mobile data is off')
        if data_owner(d._data_lane()) != k:
            self.refuse(k, 'not the data SIM')
        if self.connected() if k == 0 else d.connected():
            self.refuse(k, 'the other SIM holds the bearer')
        if time.monotonic() - self.withdrawn_at[1 - k] < self.settle:
            self.refuse(k, 'the other SIM was just withdrawn')
        if self.peer_busy(1 - k):
            # NM flushes the netdev when that device's activation ends.
            self.refuse(k, "the other SIM's NM device is still active")

    def peer_busy(self, k):
        udi = MODEM2 if k else MODEM
        bus = self.owner.bus
        try:
            def values(path, iface):
                return bus.call_sync(_NM, path, _NM_DBUS + '.Properties', 'GetAll', V('(s)', (iface,)),
                                     GLib.VariantType.new('(a{sv})'), Gio.DBusCallFlags.NO_AUTO_START,
                                     700, None).get_child_value(0)
            for path in _nm_paths(values(_NM_ROOT, _NM), 'Devices', 'Devices'):
                dev = values(path, _NM + '.Device')
                # PREPARE .. FAILED: an activation whose cleanup has not run yet.
                if _nm_field(dev, 'Udi', 's') == udi and 40 <= _nm_field(dev, 'State', 'u') <= 120:
                    return True
            return False
        except (GLib.Error, _NMIncomplete, AttributeError, TypeError, ValueError):
            return True

    def connect(self, roaming=DATA_ANY, ip_type=0, *, pending=None):
        d = self.owner
        if not self.visible():
            self.refuse(1, 'SIM 2 is not visible')
        self.require(1)
        grant = data_grant(d, 1, roaming, d.data_grants[1])
        if not d.session:
            raise DataSimRefused('session not ready')
        (v6, v4), family = select_family(BEARER2, ip_type)
        if subprocess.run(['sh', FIREWALL], check=False).returncode:
            raise RuntimeError('the firewall could not be set up')
        subprocess.run(['ip', 'link', 'set', 'dev', IFACE, 'addrgenmode', 'none'], check=False)
        dns6 = {} if v4 else {'dns%d' % i: V('s', resolver) for i, resolver in enumerate(dns64_resolvers(), 1)}
        # Firewall and link setup may have outlived the selection that started them.
        if pending is not None and not _nm_still_preparing(d.bus, pending.link):
            raise DataSimRefused('activation ended')
        if data_owner(d._data_lane()) != 1:
            self.refuse(1, 'data SIM changed')
        if session_addresses() != (v6, v4):
            raise DataSimRefused('data session changed')
        if pending is not None and not self.live_prepare(pending):
            raise DataSimRefused('activation changed')
        d.data_grants[1] = data_grant(d, 1, roaming, grant)
        self._set(**bearer_config(v6, v4, dns6, family))
        self._set(Connected=V('b', True))
        self.addresses, self.rejoin, self.refused = (v6, v4), False, None
        self.first_activation = False
        self.refresh()
        print('SIM2 data session handed over', flush=True)

    def release(self):
        # A disconnect from NM (GNOME's «Mobile data» off, nmcli, a re-activation) is
        # neither a request for recovery nor for the other SIM.
        if self.connected() or self.pending is not None:
            self.owner._data_reconnect = None
            self.rejoin = False
        self.cancel_prepare()
        self.withdraw()

    def withdraw(self):
        was = self.connected()
        self.owner.data_grants[1] = None
        none = V('a{sv}', {'method': V('u', 0)})
        self._set(Connected=V('b', False), Interface=V('s', ''), Ip4Config=none, Ip6Config=none,
                  Properties=V('a{sv}', {}), Stats=V('a{sv}', {}), ProfileId=V('i', -1),
                  ConnectionError=V('(ss)', ('', '')), Suspended=V('b', False), Multiplexed=V('b', False))
        self.addresses = None
        if was:
            self.withdrawn_at[1] = time.monotonic()
            self.refresh()
            print('SIM2 bearer withdrawn', flush=True)
        return was

    def withdraw_primary(self):
        # Symmetric with Modem/1: CONNECTED -> REGISTERED makes NM fail the device (MODEM_NO_CARRIER,
        # nm-device-modem.c modem_state_cb). The legacy 0 would read as an external disable and end
        # the link as USER_REQUESTED, which GNOME shows as «Mobile data» off.
        d = self.owner
        if d.connected():
            d._withdraw_internet(keep_session=True, state=REGISTERED)
            print('SIM1 bearer withdrawn', flush=True)
        d._nm_forget()

    def switched(self, old):
        """After a lane write: the old lane's bearer goes before the new one can be published."""
        if old == 1:
            self.withdraw()
        else:
            self.withdraw_primary()
        # A change in preference can already have withdrawn the old bearer
        # while waiting for registration. Also settle the actual lane change.
        self.withdrawn_at[old] = time.monotonic()
        self.peer_check = old, self.withdrawn_at[old] + self.peer_wait

    def reconnect_target(self, lane):
        k = 1 if lane['lane'] == 1 else 0
        up = self.connected() if k else self.owner.connected()
        # `nmcli device connect` takes the most recently used available profile, autoconnect or
        # not (nm-device.c nm_device_get_best_connection), e.g. the 1A slot profile. Ask for
        # GNOME's profile of this SIM when it is known.
        path = self.paths[k]
        argv = (['nmcli', 'connection', 'up', 'path', path, 'ifname', NMDEV_PORTS[k]] if path
                else ['nmcli', 'device', 'connect', NMDEV_PORTS[k]])
        return argv, up, self.enabled[k] is not False

    def poll(self):
        d = self.owner
        now = time.monotonic()
        lane = d._data_lane()
        owner = data_owner(lane)
        if owner != 0 and d.connected():
            self.withdraw_primary()
        if self.peer_check is not None and now >= self.peer_check[1]:
            # NM normally ends the old device's link at the StateChanged above. If it is still
            # active, the new SIM's Connect is refused and its netdev keeps stale addresses: end it
            # once per switch, then ask again for the new SIM.
            old, _ = self.peer_check
            self.peer_check = None
            if owner == 1 - old and self.peer_busy(old):
                subprocess.Popen(['nmcli', 'device', 'disconnect', NMDEV_PORTS[old]], stdin=subprocess.DEVNULL,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                print('SIM%d NM device still active after the switch: disconnect requested' % (old + 1), flush=True)
                d._data_reconnect = [now + 3, 3]
        visible = self.visible()
        if self.pending is not None:
            if not self.live_prepare(self.pending):
                self.cancel_prepare()
            elif (owner == 1 and d.session and d.present and not self.pending.checking
                  and now - self.withdrawn_at[0] >= self.settle):
                self.check_prepare(self.pending)
        if self.connected():
            if not visible:
                self.withdraw()
                self.rejoin = True                      # NM dropped the device with Modem/1
            elif (owner != 1 or not d.session or os.path.exists(SWITCH) or os.path.exists(RADIO_OFF)
                  or not os.path.exists('/sys/class/net/' + IFACE)):
                self.withdraw()
            elif session_addresses() != self.addresses:
                print('the SIM2 data session has other addresses now', flush=True)
                self.withdraw()
                self.rejoin = True
        if (self.rejoin and visible and owner == 1 and d.session and not self.connected()
                and getattr(d, '_data_reconnect', None) is None):
            self.rejoin = False
            d._data_reconnect = [now + 3, 3]
        if now - self.read_at >= self.reread:
            self.kick()

    # -- GNOME's choice of data SIM, from the NM profiles
    def settings_changed(self, *args):
        if self.timer is None:
            self.timer = GLib.timeout_add(self.quiet_ms, self._quiet)

    def _quiet(self):
        self.timer = None
        self.kick()
        return False

    def kick(self):
        self.read_at = time.monotonic()
        if self.busy:
            self.again = True
            return
        if self.owner.bus is None:
            return
        self.busy = True
        _nm_walk(self.owner.bus, _nm_choice(NMDEV_SIM_IDS), self.apply)

    def apply(self, result):
        self.busy = False
        if result is not None:
            choice, self.enabled, self.paths = result
            # Edge-triggered: a hand-written DATA_SIM_FILE stays until GNOME's choice changes.
            if choice is not None and choice != self.derived and self.store(choice):
                self.derived = choice
                print('data SIM chosen in the settings: SIM%s' % choice, flush=True)
        if self.again:
            self.again = False
            self.kick()

    @classmethod
    def store(cls, choice):
        if cls.file_choice() == choice:
            return True
        tmp = DATA_SIM_FILE + '.new'
        try:
            fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_CLOEXEC | os.O_NOFOLLOW, 0o644)
            try:
                os.write(fd, (choice + '\n').encode())
                os.fsync(fd)
            finally:
                os.close(fd)
            os.replace(tmp, DATA_SIM_FILE)
            return True
        except OSError as e:
            print('data SIM choice not saved:', e.errno, flush=True)
            return False


# D18: per-SIM ownership of calls, messages and USSD (A22X_PERSIM=1, needs A22X_SIM2_AUTOMATIC=1).
# - Modem/0 is SIM1 and Modem/1 is SIM2 for Voice, Messaging and Modem3gpp.Ussd. An object (Call, Sms) and a USSD
#   session belong to the SIM of the modem that created or announced it, for their whole life. Nothing is moved to
#   the other SIM: an operation that cannot run on its own SIM fails with Error.Core.WrongState.
# - The SIM2 card generation is its AutomaticCard line (one line per accepted card witness). An object made for
#   SIM2 records it; Send/Start are refused when that line is gone or the live sim2_v2 witness no longer equals the
#   accepted key. SIM1's generation counts the times SIM1 left READY.
# - voice-sim keeps choosing the SIM of the single IMS registration (ims_lane). It no longer redirects Modem/0.
# - Incoming SMS: a lane-aware spool producer names its files <hash>.sim1.hex / <hash>.sim2.hex. A plain <hash>.hex
#   has no proven source; it stays on Modem/0 as before (logged once), never guessed onto Modem/1.
# - A22X_PERSIM_LEGACY_SMS=send (stock Chatty 0.8.7: it receives from every modem but sends through the first one):
#   incoming messages stay on their own modem only; a message created on Modem/0 is sent through the SIM in sms-sim
#   (same rule as below) and stays listed on Modem/0. Live evidence 15.12: mode 1 + stock Chatty stored SIM2 SMS twice.
# - A22X_PERSIM_LEGACY_SMS=1 (single-modem clients such as stock Chatty): Modem/0 also lists SIM2's messages, and a
#   message created on Modem/0 belongs to the SIM in /etc/a22x/sms-sim (else voice-sim, for migration), fixed at
#   Create. A chosen SIM that is not available refuses Create; there is no fallback to the other SIM.
PERSIM_IFACES = (I + '.Modem.Voice', I + '.Modem.Messaging', I + '.Modem.Modem3gpp.Ussd')
SMS_SIM_FILE = '/etc/a22x/sms-sim'
EMERGENCY = frozenset(('112', '911', '999', '000', '08', '110', '118', '119'))


class PerSimRefused(RuntimeError):
    """A SIM-bound operation that cannot run on its own SIM now. Never retried on the other SIM."""
    def __init__(self, error, text):
        super().__init__(text)
        self.error = error


def call_destination(fields):
    """Keep local formatting but reject any characters that could change the destination."""
    if set(fields) - {'number'}:
        raise PerSimRefused('Unsupported', 'unsupported call property')
    raw = fields.get('number')
    if not isinstance(raw, str) or not re.fullmatch(r'[0-9+*# .()-]{1,128}', raw):
        raise PerSimRefused('InvalidArgs', 'invalid call destination')
    number = re.sub(r'[ .()-]', '', raw)
    if not re.fullmatch(r'\+?[0-9*#]{1,80}', number):
        raise PerSimRefused('InvalidArgs', 'invalid call destination')
    return number


def voice_create_types(args):
    fields = args.get_child_value(0)
    seen = set()
    for i in range(fields.n_children()):
        pair = fields.get_child_value(i)
        name = pair.get_child_value(0).get_string()
        if name in seen or name == 'number' and pair.get_child_value(1).get_variant().get_type_string() != 's':
            raise PerSimRefused('InvalidArgs', 'invalid call property type or duplicate key')
        seen.add(name)


def sms_create_types(args):
    """Validate the actual wire types before unpacking loses signedness and duplicate keys."""
    data = args.get_child_value(0)
    types = {'text': 's', 'number': 's', 'data': 'ay', 'validity': '(uv)', 'delivery-report-request': 'b'}
    keys = set()
    for i in range(data.n_children()):
        entry = data.get_child_value(i)
        name = entry.get_child_value(0).get_string()
        value = entry.get_child_value(1).get_variant()
        if name in keys or name in types and value.get_type_string() != types[name]:
            raise PerSimRefused('InvalidArgs', 'invalid SMS property type or duplicate key')
        keys.add(name)
        if name == 'validity' and value.get_child_value(1).get_variant().get_type_string() != 'u':
            raise PerSimRefused('InvalidArgs', 'invalid SMS validity type')


def sms_draft(fields):
    """Only implement options the underlying SMS-SUBMIT encoder can honor."""
    if set(fields) - {'number', 'text', 'data', 'delivery-report-request', 'validity'}:
        raise PerSimRefused('Unsupported', 'unsupported SMS property')
    number = fields.get('number', '')
    if not isinstance(number, str) or not re.fullmatch(r'[+0-9 .()-]{1,64}', number):
        raise PerSimRefused('InvalidArgs', 'invalid destination')
    number = re.sub(r'[ .()-]', '', number)
    if not re.fullmatch(r'\+?[0-9]{1,20}', number):
        raise PerSimRefused('InvalidArgs', 'invalid destination')
    text = fields.get('text')
    if fields.get('data'):
        if text:
            raise PerSimRefused('InvalidArgs', 'choose either text or data')
        raise PerSimRefused('Unsupported', 'binary SMS submission is unavailable')
    if not isinstance(text, str) or not text or len(text) > 255 * 153:
        raise PerSimRefused('InvalidArgs', 'invalid SMS text length')
    report = fields.get('delivery-report-request', False)
    validity = fields.get('validity', (0, 0))
    if (type(report) is not bool or not isinstance(validity, tuple) or len(validity) != 2 or
            any(type(n) is not int for n in validity)):
        raise PerSimRefused('InvalidArgs', 'invalid SMS options')
    kind, minutes = validity
    if kind not in (0, 1):
        raise PerSimRefused('Unsupported', 'only relative validity is supported')
    if kind == 0 and minutes != 0 or kind == 1 and not 1 <= minutes <= 635040:
        raise PerSimRefused('InvalidArgs', 'invalid SMS validity')
    return dict(SMS_PROPS, State=V('u', 0), PduType=V('u', 2), Storage=V('u', 0),
                Number=V('s', number), Text=V('s', text), DeliveryReportRequest=V('b', report),
                Validity=V('(uv)', (kind, V('u', minutes))))


def sms_file_lane(f):
    """The receiving SIM of a spool file: 0, 1, or None when the producer did not record it."""
    name = getattr(f, 'name', str(f))
    if name.endswith('.sim2.hex'):
        return 1
    if name.endswith('.sim1.hex'):
        return 0
    return None


class PerSim:
    VOICE, MSG, USSD = PERSIM_IFACES
    guard = None
    BASE = object()     # voice_modem(): continue with the shared call logic

    def __init__(self, owner):
        self.owner = owner
        legacy = os.environ.get('A22X_PERSIM_LEGACY_SMS', '')
        self.legacy_sms = legacy == '1'                  # Modem/0 also lists SIM2's messages (clients watching one modem)
        self.legacy_send = legacy in ('1', 'send')       # Modem/0 Create follows sms-sim (clients sending via the first modem)
        self.created_on0 = set()                         # messages a client created on Modem/0 stay visible there
        self.line = None            # the SIM2 line Modem/1 was last published for
        self.owner_of = {}          # Call/Sms path -> (lane, generation token or None)
        self.unattributed = False
        voice, msg = PROPS[MODEM][self.VOICE], PROPS[MODEM][self.MSG]
        PROPS[MODEM2] = {
            self.VOICE: {'Calls': V('ao', []), 'EmergencyOnly': V('b', False),
                         'A22xCallManagement': voice['A22xCallManagement']},
            self.MSG: {'Messages': V('ao', []), 'SupportedStorages': msg['SupportedStorages'],
                       'DefaultStorage': msg['DefaultStorage']},
            self.USSD: {'State': V('u', 1), 'NetworkNotification': V('s', ''), 'NetworkRequest': V('s', '')},
        }

    # -- Modem/1 export (called by the SIM2 line while publishing or revising)
    def overlay(self, line, objects):
        if not objects or MODEM2 not in objects:
            return objects
        if line is not self.line:
            self.rebind(line)
        for iface in PERSIM_IFACES:
            objects[MODEM2][iface] = PROPS[MODEM2][iface]     # the live dicts: one source for Get and signals
        m = objects[MODEM2][MM_MODEM]
        if m['State'].unpack() == 0 and m['UnlockRequired'].unpack() == 1:
            m['State'] = V('i', MM_ENABLED)     # as Sim2Data: READY card, no registration claim
        return objects

    @staticmethod
    def xml_extension(path, interface):
        if path == MODEM2 and interface in PERSIM_IFACES:
            return re.sub(r'<property [^>]*/>', '', XML[interface])
        return ''

    def handler(self, fallback):
        def route(bus, sender, path, iface, method, args, inv):
            if path == MODEM2 and iface in PERSIM_IFACES:
                return self.owner.call(bus, sender, path, iface, method, args, inv)
            return fallback(bus, sender, path, iface, method, args, inv)
        return route

    def exported(self):
        line = getattr(self.owner.sim2, 'line', None)
        return bool(line is not None and line.objects and getattr(line, 'services', None) is self and
                    line.bus is not None and self.VOICE in line.objects.get(MODEM2, {}))

    def rebind(self, line):
        """A new SIM2 card generation: its predecessor's unsent messages and finished calls are revoked."""
        old, self.line = self.line, line
        d = self.owner
        if old is not None:
            d.centre2 = None            # SIM2's service centre belonged to the old card
        dropped = False
        for path, (lane, gen) in list(self.owner_of.items()):
            if lane != 1 or gen is None or gen is line:
                continue
            if path in d.calls and d.call_value(path) in (0, d.TERMINATED):
                del d.calls[path]
                d.announced.discard(path)
            elif (path in d.sms and PROPS[path][I + '.Sms']['PduType'].unpack() == 2 and
                  PROPS[path][I + '.Sms']['State'].unpack() != 4):
                d.sms.pop(path)
            else:
                continue
            d.remove(path)
            dropped = True
        if dropped:
            print('SIM2 card changed: its earlier unsent messages and finished calls revoked', flush=True)
        self.publish_calls()
        self.publish_messages()

    # -- ownership and card generation
    def lane_of(self, path):
        return self.owner_of.get(path, (0, None))[0]

    @staticmethod
    def lane_for(modem):
        return 1 if modem == MODEM2 else 0

    def own(self, path, lane, gen):
        self.owner_of[path] = (lane, gen)
        if self.owner.authority is not None and self.owner.authority.last is not None:
            self.owner.authority.bind(path, lane, gen)

    def card_now(self, lane):
        """(generation token, live SIM2 evidence) or None when that SIM cannot be used now."""
        d = self.owner
        if lane == 0:
            if getattr(d, 'sim_prev', None) != 'READY':
                return None
            try:
                status = _read_text(SIM_STATUS)
            except OSError:
                return None
            rows = [s for s in status.splitlines() if s.startswith('SIM1 ')]
            current = re.match(r'^SIM1 READY events=([0-9]{1,10})(?: |$)', rows[0]) if len(rows) == 1 else None
            if current is None or not 0 < int(current[1]) <= 0xffffffff:
                return None
            return ('sim1', getattr(d, 'sim1_gen', 0), int(current[1])), None
        s = d.sim2
        line = getattr(s, 'line', None)
        if line is None or not line.objects or getattr(line, 'services', None) is not self:
            return None
        ev = slot2_sample_now()
        if ev is None or ev.sample.status != 'READY' or LocalSlot2.witness(ev) != getattr(s, 'candidate', None):
            return None
        return line, ev

    def token(self, lane):
        now = self.card_now(lane)
        return now[0] if now else None

    @staticmethod
    def same(lane, old, current):
        # SIM1 has an event tuple. SIM2 is the *particular* published line,
        # even if the replacement has all the same visible attributes.
        return old is not None and (old is current if lane else old == current)

    def require(self, lane, gen=None, *, voice=False, number=''):
        now = self.card_now(lane)
        if now is None:
            raise PerSimRefused('WrongState', 'SIM %d is not available' % (lane + 1))
        token, ev = now
        if self.guard is not None and (lane != self.guard[0] or not self.same(lane, self.guard[1], token)):
            raise PerSimRefused('WrongState', 'Adapter SIM changed before dispatch')
        if gen is not None and not self.same(lane, gen, token):
            raise PerSimRefused('WrongState', 'SIM %d changed since this object was created' % (lane + 1))
        d = self.owner
        if (voice and lane == 1 and number not in EMERGENCY and ev.sample.cs not in (2, 6) and
                not (getattr(d, 'ims_proc_lane', 0) == 1 and d.ims_registered)):
            raise PerSimRefused('WrongState', 'SIM 2 is not registered for calls')
        return token

    # -- voice
    def calls_on(self, lane):
        return [p for p in self.owner.calls if self.lane_of(p) == lane]

    def publish_calls(self):
        d = self.owner
        d.update(MODEM, self.VOICE, Calls=V('ao', self.calls_on(0)))
        d.update(MODEM2, self.VOICE, Calls=V('ao', self.calls_on(1)))

    def call_signal(self, path, signal):
        if not self.lane_of(path):
            self.owner.emit(MODEM, self.VOICE, signal, V('(o)', (path,)))
        elif self.exported():
            self.owner.emit(MODEM2, self.VOICE, signal, V('(o)', (path,)))

    def start_call(self, path):
        d = self.owner
        lane, gen = self.owner_of.get(path, (None, None))
        number = PROPS[path][I + '.Call']['Number'].unpack()
        try:
            if lane not in (0, 1) or gen is None:
                raise PerSimRefused('WrongState', 'missing call owner')
            self.require(lane, gen, voice=True, number=number)
            d.claim_voice(path, 'Start')
        except PerSimRefused:
            # A definite rejection before any dispatch leaves no live call.
            # Keep the object for its client, but release the shared DSDS slot.
            # A previous attempt may still have reached CS or IMS.
            if path not in d.voice_attempts and d.call_value(path) == 0:
                d.call_state(path, d.TERMINATED, 6, batch=True)
            raise
        if lane:
            print('SIM2 outgoing call', flush=True)
            if not (getattr(d, 'ims_proc_lane', 0) == 1 and d.volte_start(path)):
                d.call_lane = 1
                d.command('dial1 ' + number)
        else:
            d.call_lane = 0
            if getattr(d, 'ims_proc_lane', 0) == 1 or not d.volte_start(path):
                d.command('dial ' + number)

    def fallback_dial(self, path):
        lane = self.lane_of(path)
        self.owner.call_lane = lane
        self.owner.command(('dial1 ' if lane else 'dial ') + PROPS[path][I + '.Call']['Number'].unpack())

    def voice_modem(self, modem, method, args):
        """Modem-level Voice methods on one SIM's calls. BASE: the shared call logic continues."""
        d, lane = self.owner, self.lane_for(modem)
        if method == 'ListCalls':
            return V('(ao)', (self.calls_on(lane),))
        if method == 'CreateCall':
            number = call_destination(args[0])
            if d.call_current() or d.ims_owns_voice():
                raise RuntimeError('there is a call already')
            gen = self.require(lane, voice=True, number=number)
            path = d.call_add(2, number, lane=lane, gen=gen)
            d.announce(path)
            return V('(o)', (path,))
        if method == 'DeleteCall':
            if args[0] in d.calls and self.lane_of(args[0]) != lane:
                raise PerSimRefused('InvalidArgs', 'the call belongs to the other SIM')
            return self.BASE
        if method in ('HangupAll', 'HoldAndAccept', 'HangupAndAccept'):
            active = [p for p in d.calls if d.call_value(p) != d.TERMINATED]
            mine = [p for p in active if self.lane_of(p) == lane]
            if len(mine) != len(active):
                if method == 'HangupAll' and not mine:
                    return None             # only the other SIM's call: never touched from here
                raise PerSimRefused('WrongState', 'the call is on the other SIM')
            if not active and method == 'HangupAll':
                return None  # No target. Never address a port with an unbound release.
        return self.BASE

    # -- messages
    def messages_on(self, lane):
        sms = self.owner.sms
        if lane == 0 and self.legacy_sms:
            return list(sms)
        if lane == 0:
            return [p for p in sms if self.lane_of(p) == 0 or p in self.created_on0]
        return [p for p in sms if self.lane_of(p) == lane and p not in self.created_on0]

    def modems_of(self, path):
        if self.lane_of(path) == 0 or path in self.created_on0:
            return [MODEM]
        return [MODEM, MODEM2] if self.legacy_sms else [MODEM2]

    def publish_messages(self):
        d = self.owner
        d.update(MODEM, self.MSG, Messages=V('ao', self.messages_on(0)))
        d.update(MODEM2, self.MSG, Messages=V('ao', self.messages_on(1)))

    def message_signal(self, path, signal, args, modems=None):
        for modem in modems or self.modems_of(path):
            if modem == MODEM or self.exported():
                self.owner.emit(modem, self.MSG, signal, args)

    def preferred_sms_lane(self):
        """Modem/0's SIM for new messages in the legacy mode: sms-sim, else voice-sim (migration), else SIM1."""
        for name in (SMS_SIM_FILE, VOICE_SIM_FILE):
            try:
                value = _read_text(name).strip()
            except OSError:
                continue
            return 1 if value == '2' else 0
        return 0

    def create_message(self, modem, args):
        d = self.owner
        lane = self.lane_for(modem)
        if modem == MODEM and self.legacy_send:
            lane = self.preferred_sms_lane()
        gen = self.require(lane)
        path = d.add('Sms', sms_draft(args[0]))
        d.sms[path] = {'attempted': False}
        self.own(path, lane, gen)
        if modem == MODEM and self.legacy_send and not self.legacy_sms:
            self.created_on0.add(path)
        d.sms_list()
        self.message_signal(path, 'Added', V('(ob)', (path, False)))
        return V('(o)', (path,))

    def check_send(self, path):
        lane, gen = self.owner_of.get(path, (0, None))
        props = PROPS[path][I + '.Sms']
        if gen is None or props['PduType'].unpack() != 2:
            raise PerSimRefused('WrongState', 'only a message created for sending can be sent')
        if props['State'].unpack() != 0 or self.owner.sms[path].get('attempted'):
            raise PerSimRefused('WrongState', 'the message has already had a submission attempt')
        self.require(lane, gen)

    def next_lane(self):
        """The SIM of the outbox head. A head whose SIM changed or went away fails without reaching any modem."""
        d = self.owner
        while d.outbox:
            path = d.outbox[0][0]
            lane, gen = self.owner_of.get(path, (0, None))
            try:
                if gen is None:
                    raise PerSimRefused('WrongState', 'missing SMS owner')
                self.require(lane, gen)
                return lane
            except PerSimRefused:
                d.outbox = [x for x in d.outbox if x[0] != path]
                d.sms_finish(path, False, error='WrongState')
                print('message not sent: SIM%d changed or not available' % (lane + 1), flush=True)
        return None

    def check_delete(self, modem, path):
        if path in self.owner.sms and modem not in self.modems_of(path):
            raise PerSimRefused('InvalidArgs', 'the message belongs to the other SIM')

    def note_unattributed(self):
        if not self.unattributed:
            self.unattributed = True
            print('incoming SMS without a recorded SIM shown on Modem/0: the spool producer is not lane-aware',
                  flush=True)

    # -- USSD: one session at a time, on the SIM of the modem that started it
    def ussd_busy(self, lane):
        d = self.owner
        other = PROPS[MODEM if lane else MODEM2][self.USSD]['State'].unpack()
        return (other != 1 or (d.ussd_inv is not None and d.ussd_lane != lane) or
                bool(lane and d.ussi_id))


class AuthorityReply:
    """Keep the original invocation until the ordinary MM handler completes, including SMS and USSD."""
    def __init__(self, invocation):
        self.invocation = invocation

    def return_value(self, value):
        items = [] if value is None else [value.get_child_value(i) for i in range(value.n_children())]
        self.invocation.return_value(V('(av)', (items,)))

    def return_dbus_error(self, name, reason):
        self.invocation.return_dbus_error(name, reason)


class ModemAuthority:
    """Private, service-UID interface. The standard MM objects remain the sole implementation."""
    NAME = 'org.a22x.ModemAuthority1'
    UID = os.geteuid()
    SIGNATURE = '(ua{o(outu)}a{o(utb)})'
    BODY = '''<method name="GetSnapshot"><arg type="u" direction="out"/>
        <arg type="a{o(outu)}" direction="out"/><arg type="a{o(utb)}" direction="out"/></method>
        <signal name="Changed"/>
        <method name="Invoke"><arg type="o" direction="in"/><arg type="t" direction="in"/>
        <arg type="o" direction="in"/><arg type="s" direction="in"/>
        <arg type="av" direction="in"/><arg type="av" direction="out"/></method>'''
    ROUTES = {
        'CreateCall': (PerSim.VOICE, ('a{sv}',)), 'Create': (PerSim.MSG, ('a{sv}',)),
        'Start': (I + '.Call', ()), 'Accept': (I + '.Call', ()), 'Hangup': (I + '.Call', ()),
        'Send': (I + '.Sms', ()), 'Initiate': (PerSim.USSD, ('s',)),
        'Respond': (PerSim.USSD, ('s',)), 'Cancel': (PerSim.USSD, ()),
    }

    def __init__(self, owner):
        self.owner = owner
        self.tokens = [None, None]
        self.serials = [0, 0]
        self.children = {}
        self.last = None

    def authorize(self, bus, sender, mutating):
        d = self.owner
        if not d.owns_bus_name or bus is not d.bus:
            raise PerSimRefused('WrongState', 'Modem owner not active')
        if not sender or not sender.startswith(':'):
            raise PerSimRefused('Unauthorized', 'A service connection is required')

        def query(method, name, signature):
            answer = bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
                                   method, V('(s)', (name,)), GLib.VariantType.new(signature),
                                   Gio.DBusCallFlags.NO_AUTO_START, 800, None)
            return answer.unpack()[0]
        try:
            if (query('GetConnectionUnixUser', sender, '(u)') == self.UID and
                    (not mutating or query('GetNameOwner', 'org.ofono', '(s)') == sender)):
                return
        except GLib.Error:
            pass
        raise PerSimRefused('Unauthorized', 'Adapter identity not available')

    def visible_token(self, k):
        d, p = self.owner, self.owner.persim
        if not d.owns_bus_name or not d.present or d.blocked or not p or (k and not p.exported()):
            return None
        objects = d.sim2.objects if k else PROPS
        path, sim = (MODEM2, SIM2) if k else (MODEM, SIM)
        try:
            modem = objects[path][MM_MODEM]
            if (modem['Sim'].unpack() != sim or not objects[sim][MM_SIM]['Active'].unpack() or
                    modem['UnlockRequired'].unpack() not in (1, 3, 5)):
                return None
            return p.token(k)
        except (OSError, KeyError, ValueError, UnicodeError):
            return None

    def refresh(self):
        for k in (0, 1):
            token = self.visible_token(k)
            if token is not None and not PerSim.same(k, self.tokens[k], token):
                self.serials[k] += 1
            self.tokens[k] = token
        now = tuple(self.serials[k] if self.tokens[k] is not None else 0 for k in (0, 1))
        previous, self.last = self.last, now
        if previous is not None and previous != now and self.owner.owns_bus_name:
            self.owner.emit(ROOT, self.NAME, 'Changed', V('()', ()))
        return now

    def withdraw(self, k):
        # An immediate re-export may carry the same public values and occur
        # between two polls. Revoke the old epoch before that can happen.
        if self.last is not None and self.tokens[k] is not None:
            self.tokens[k] = None
            self.last = tuple(0 if i == k else n for i, n in enumerate(self.last))
            if self.owner.owns_bus_name:
                self.owner.emit(ROOT, self.NAME, 'Changed', V('()', ()))

    def bind(self, path, k, token):
        if token is not None and not PerSim.same(k, token, self.tokens[k]):
            self.refresh()
        self.children[path] = (k, self.serials[k] if PerSim.same(k, token, self.tokens[k]) else 0)

    def snapshot(self):
        d, p = self.owner, self.owner.persim
        current = self.refresh()
        modems, children = {}, {}
        submitted = {e[0] for e in d.outbox}
        for k, path in enumerate((MODEM, MODEM2)):
            if not current[k]:
                continue
            flags = 0x45  # voice, USSD, one release after answer
            if not p.legacy_send and not p.legacy_sms:
                flags |= 2
            if (d.ussd_lane == k and p.same(k, d.ussd_gen, self.tokens[k])
                    and PROPS[path][p.USSD]['State'].unpack() in (2, 3)):
                flags |= 8
            if k in d.sms_uncertain:
                flags |= 32
            modems[path] = [(SIM, SIM2)[k], k+1, current[k], flags]
        for path, (k, token) in p.owner_of.items():
            if k not in (0, 1) or not p.same(k, token, self.tokens[k]):
                continue
            line = (MODEM, MODEM2)[k]
            if path in d.calls:
                pending = path in d.voice_attempts and d.call_value(path, 'State') != d.TERMINATED
            elif path in d.sms:
                pending = path in submitted or PROPS[path][I + '.Sms']['State'].unpack() == 4
                if pending:
                    modems[line][3] |= 16
            else:
                continue
            # A previously known object may outlive deletion and republication
            # of its parent. Never assign that object to the replacement.
            binding = self.children.setdefault(path, (k, current[k]))
            if binding == (k, current[k]):
                children[path] = (k+1, current[k], pending)
        return {key: tuple(value) for key, value in modems.items()}, children

    def invoke(self, bus, sender, args, inv):
        d, p = self.owner, self.owner.persim
        modem, generation, target, method = [args.get_child_value(i).unpack() for i in range(4)]
        route = self.ROUTES.get(method)
        if route is None:
            raise PerSimRefused('Unsupported', 'Unsupported operation')
        interface, signature = route
        array = args.get_child_value(4)
        if array.n_children() != len(signature):
            raise PerSimRefused('InvalidArgs', 'Unexpected argument count')
        values = [array.get_child_value(i).get_variant() for i in range(len(signature))]
        if tuple(arg.get_type_string() for arg in values) != signature:
            raise PerSimRefused('InvalidArgs', 'Unexpected argument type')
        if modem not in (MODEM, MODEM2):
            raise PerSimRefused('NotFound', 'Unknown modem')
        k = p.lane_for(modem)
        modems, children = self.snapshot()
        if not generation or modem not in modems or modems[modem][2] != generation:
            raise PerSimRefused('WrongState', 'Modem generation changed')
        flags = modems[modem][3]
        if interface in PERSIM_IFACES:
            if target != modem:
                raise PerSimRefused('InvalidArgs', 'Expected the modem itself')
        else:
            if target not in d.calls and target not in d.sms:
                raise PerSimRefused('NotFound', 'Unknown child')
            if children.get(target, ())[:2] != (k+1, generation):
                raise PerSimRefused('WrongState', 'Child ownership not established')
            if interface not in PROPS.get(target, {}):
                raise PerSimRefused('InvalidArgs', 'Wrong child type')
        if interface in (p.MSG, I+'.Sms') and not flags & 2:
            raise PerSimRefused('Unsupported', 'Explicit SMS routing required')
        if method in ('Respond', 'Cancel') and not flags & 8:
            raise PerSimRefused('WrongState', 'No active dialogue on this SIM')
        if p.guard is not None:
            raise PerSimRefused('InProgress', 'Another adapter call is being dispatched')
        # Preserve the exact argument wire types, including any nested a{sv}.
        inner = GLib.Variant.new_tuple(*values)
        p.guard = (k, self.tokens[k])
        try:
            d.call(bus, sender, target, interface, method, inner, AuthorityReply(inv))
        finally:
            p.guard = None

    def request(self, bus, sender, method, args, inv):
        self.authorize(bus, sender, method == 'Invoke')
        if method == 'GetSnapshot':
            modems, children = self.snapshot()
            inv.return_value(V(self.SIGNATURE, (1, modems, children)))
        elif method == 'Invoke':
            self.invoke(bus, sender, args, inv)
        else:
            raise PerSimRefused('Unsupported', 'Unsupported adapter method')


class Modemd:
    authority = None
    persim = None           # D18 PerSim when A22X_PERSIM=1
    sim1_gen = 0            # D18: times SIM1 left READY (its card generation)

    def __init__(self):
        self.bus = None
        self.radio_events = None
        self.owns_bus_name = False
        source2 = os.environ.get('A22X_SIM2_READONLY')
        self.sim2 = ReadOnlySlot2(source2) if source2 in ('card', 'v1') else None
        if source2 == 'v2':
            self.sim2 = ReadOnlySlot2V2()
        elif source2 is None and os.environ.get('A22X_SIM2_LOCAL'):
            local = (SettingsSlot2 if os.environ.get('A22X_SIM2_READS') == '1' else LocalSlot2)(
                os.environ['A22X_SIM2_LOCAL'])
            if local.selection is not None:
                self.sim2 = local
        elif (source2 is None and not os.environ.get('A22X_SIM2_LOCAL') and
              not os.environ.get('A22X_SIM2_READS') and os.environ.get('A22X_SIM2_AUTOMATIC') == '1'):
            self.sim2 = AutomaticSecond(self)
        self.data2 = None
        self.data_grants = [None, None]
        if os.environ.get('A22X_SIM2_NMDEV') == '1':
            if isinstance(self.sim2, AutomaticSecond):
                self.data2 = Sim2Data(self)
            else:
                print('A22X_SIM2_NMDEV needs A22X_SIM2_AUTOMATIC=1: ignored', flush=True)
        if os.environ.get('A22X_PERSIM') == '1':
            if isinstance(self.sim2, AutomaticSecond):
                self.persim = PerSim(self)
            else:
                print('A22X_PERSIM needs A22X_SIM2_AUTOMATIC=1: ignored', flush=True)
        self.ids = []                 # modem and bearer registrations
        self.sim_id = None            # SIM1 may disappear independently
        self.primary_missing = False
        self._data_removed_ms = None
        self._data_publication_revision = 0
        self._first_alias_until = None
        self.present = False
        self.loop = GLib.MainLoop()
        self.calls, self.sms, self.objects, self.n = {}, {}, {}, 0    # call and message objects by path
        self.voice_attempts = {}
        self.call_seq = None
        self.announced = set()
        self.cs_query = self.cs_action = self.cs_floor = None
        self.cs_recheck = False
        self.cs_closing = {}
        # Explicit per-transport opt-in at service start. Desktop packaging
        # checks old clients that might reject call waiting. The running
        # service must also support API clients on a headless installation.
        self.cs_enabled = os.environ.get('A22X_CS_MULTI') == '1'
        self.ims_multi_enabled = os.environ.get('A22X_IMS_MULTI') == '1'
        PROPS[MODEM][I + '.Modem.Voice']['A22xCallManagement'] = V(
            'b', self.cs_enabled or self.ims_multi_enabled)
        self.voice = self.awake = None
        self.bt_request = None
        self.bt_releasing = None
        self.bt_confirming = None
        self.bt_attempted = False
        self.bt_since = 0.0
        self.volte = None                     # one-shot cleanup helper, mutually exclusive with ims_proc
        self.volte_path, self.volte_can_fallback = None, False
        self.ims_proc, self.ims_registered = None, False
        self.ims_stopping = self.ims_pending_end = False
        self.ims_retry_at, self.ims_backoff = 0.0, 30
        self.ims_stop_at = None
        self.ims_buffer = bytearray()
        self.multi_bind(None)
        self.volte_clean_at, self.volte_clean_tries = -1e9, 0
        self.volte_alias = self.volte_up = None
        self.volte_retry_at, self.volte_retry_delay = 0.0, 5
        self.centre, self.centre2, self.outbox, self.ref = None, None, [], 0
        self.sms_pending = None
        self.sms_uncertain = set()
        self.sms_centres = {}
        # Airplane mode (GNOME) blocks Wi-Fi and Bluetooth and switches the cellular modem off together; the cellular
        # tile only does the latter. Both moments are kept: airplane mode when they lie within a few seconds.
        self.blocked, self.blocked_at, self.off_at = False, -100.0, 0.0
        self.modes_done = False
        self.session, self.asked_at = False, 0.0
        self.apn_written, self.apn_at = None, -1e9      # the last line given to the module's apn file, and when
        self.home, self.imsi_seq, self.imsi_at = None, None, -1e9    # the SIM's home network, from its IMSI (D5)
        self.imsi_received = False
        self.initial_pending = None
        self.imsi_high = 0  # Highest SEC sequence seen, even without a pending identity request
        self.ussi_cookie, self.ussi_mode = None, None
        self.ussi_probe, self.ussi_selected = None, False
        self.ussi_id, self.ussi_until = None, None
        self.cb_seq, self.cb_pending = None, None
        self.cb_dedicated, self.cb_pages, self.cb_seen = False, {}, {}
        self.ussd_inv, self.ussd_at, self.sec_seq = None, 0.0, None    # the USSD request waiting for the network
        self.dtmf, self.dtmf_path, self.dtmf_on = [], None, False    # tones to play, their call, a tone sounding

        self.mms = a22x_mms.Bridge(
            self, mm=I, modem=MODEM, bearer=BEARER, variant=V, properties=PROPS,
            interfaces=XML, internet=IFACE, ims='a22x1', connected_state=CONNECTED,
            clock=lambda: time.clock_gettime(time.CLOCK_BOOTTIME))

    def mms_begin(self):
        # The dedicated session backend is the sole caller. No APN_CTL writes.
        return self.mms.begin(INBOX, providers=PROVIDERS, apns=APNS_CONF)

    # -- D-Bus
    def acquired(self, bus, name):
        # GIO invokes this before RequestName, even on conflict. Export only
        # the root here. The owner callback starts the radio readers.
        self.bus = bus
        self.export(ROOT, I, XML[I])
        self.export(ROOT, CA, XML[CA])
        if self.persim is not None:
            self.authority = ModemAuthority(self)
            self.export(ROOT, self.authority.NAME, self.authority.BODY)
        bus.register_object(ROOT, info('org.freedesktop.DBus.ObjectManager', OM), self.call, None, None)

    def start_owned(self, bus):
        # A stale caller must not accidentally address a fresh SMS or call
        # when this service restarts and the bus assigns a new unique name.
        self.n = (int(bus.get_unique_name().rsplit('.', 1)[-1]) % 65536) << 15
        self.blocked = airplane()
        if isinstance(self.sim2, AutomaticSecond) and self.sim2.profile:
            for interface in (_NM + '.Settings', _NM_SETTINGS):
                bus.signal_subscribe(_NM, interface, None, None, None, Gio.DBusSignalFlags.NONE,
                                     self.sim2.invalidate_settings)
        if self.data2 is not None:
            self.data2.export()
            for interface in (_NM + '.Settings', _NM_SETTINGS):
                bus.signal_subscribe(_NM, interface, None, None, None, Gio.DBusSignalFlags.NONE,
                                     self.data2.settings_changed)
        # The tile writes NetworkManager's WwanEnabled property: follow it.
        nm = 'org.freedesktop.NetworkManager'
        bus.signal_subscribe(nm, 'org.freedesktop.DBus.Properties', 'PropertiesChanged', '/org/freedesktop/NetworkManager',
                             nm, Gio.DBusSignalFlags.NONE, self.nm_changed)
        try:
            r = bus.call_sync(nm, '/org/freedesktop/NetworkManager', 'org.freedesktop.DBus.Properties', 'Get',
                              V('(ss)', (nm, 'WwanEnabled')), None, Gio.DBusCallFlags.NONE, 3000, None)
            on = r.unpack()[0]
            if not on and self.blocked:
                self.blocked_at = time.monotonic()      # both off at the start: airplane mode from before
            self.enable(on)
        except GLib.Error as e:
            print('NetworkManager:', type(e).__name__, file=sys.stderr)
        GLib.timeout_add(2000, self.poll)
        GLib.timeout_add(250, lambda: self.poll() and not self.present)     # quicker until the session first opens
        if os.environ.get('A22X_EVENT_RX') == 'v1':
            self.radio_events = RadioEvents(self)
        else:
            GLib.timeout_add(150, self.call_poll)
        GLib.timeout_add(1000, self.sms_poll)
        self.poll()

    def nm_changed(self, bus, sender, path, iface, signal, args):
        changed = args.unpack()[1]
        if 'WwanEnabled' in changed:
            self.enable(changed['WwanEnabled'])

    def export(self, path, iface, body):
        return self.bus.register_object(path, info(iface, body), self.call, self.get, None)

    def get(self, bus, sender, path, iface, name):
        if path == MODEM and iface == I + '.Modem.Messaging' and name == 'Messages':
            inbox = getattr(self, '_sms2', None)
            if inbox is not None:
                inbox.valid()
        return PROPS[path][iface][name]

    def managed(self):
        visible = {MODEM: PROPS[MODEM]} if self.present else {}
        if self.sim2 is not None and self.sim2.objects:
            visible[MODEM2] = self.sim2.objects[MODEM2]
        inbox = getattr(self, '_sms2', None)
        if inbox is not None and inbox.valid() and inbox.mask & 2:
            visible[MODEM2] = {**visible[MODEM2], inbox.messaging: inbox.props()}
        return visible

    def call(self, bus, sender, path, iface, method, args, inv):
        if getattr(self, '_claiming', False):
            return inv.return_dbus_error(I + '.Error.Core.WrongState', 'Modem owner not ready')
        plane = getattr(self, 'data2', None)
        if plane is not None and path == BEARER2:
            return plane.call(bus, sender, path, iface, method, args, inv)
        try:
            if path == ROOT and iface == ModemAuthority.NAME and self.authority is not None:
                return self.authority.request(bus, sender, method, args, inv)
            if path in (MODEM2, SIM2) and not (self.persim is not None and path == MODEM2 and iface in PERSIM_IFACES):
                return ReadOnlySlot2.reject(bus, sender, path, iface, method, args, inv)
            if path == MODEM and method in ('Disconnect', 'DeleteBearer'):
                target = args.unpack()[0]
                # Only Simple.Disconnect has an all-bearers sentinel. A foreign
                # path must never be treated as a request to drop the default.
                if not (target == BEARER or (method == 'Disconnect' and target == '/') or
                        (target == self.mms.path and self.mms.context is not None)):
                    inv.return_dbus_error(I + '.Error.Core.InvalidArgs', 'Unknown bearer')
                    return
            if iface == CA:
                inv.return_value(V('(b)', (self.call_audio(method, args.unpack()[0]),)))
            elif iface == I + '.Sim':
                self.sim_call(method, args.unpack(), inv)
            elif iface in (I + '.Modem.Voice', I + '.Call'):
                if method == 'CreateCall':
                    voice_create_types(args)
                inv.return_value(self.voice_call(path, iface, method, args.unpack()))
            elif iface == I + '.Modem.Modem3gpp.Ussd':
                self.ussd_call(method, args.unpack(), inv, path)
            elif iface in (I + '.Modem.Messaging', I + '.Sms'):
                if method == 'Create':
                    sms_create_types(args)
                if method == 'Send':
                    # Preserve the invocation until the last part is acknowledged.
                    self.message_call(path, iface, method, args.unpack(), inv)
                else:
                    inv.return_value(self.message_call(path, iface, method, args.unpack()))
            elif method == 'GetManagedObjects':
                inv.return_value(V('(a{oa{sa{sv}}})', (self.managed(),)))
            elif method == 'Enable':
                self.enable(args.unpack()[0])
                inv.return_value(None)
            elif self.mms.reserved(path, iface, method, args.unpack()):
                inv.return_dbus_error(I + '.Error.Core.Unsupported', 'Dedicated MMS bearer is driver-owned')
            elif method == 'ListBearers':
                self.mms.check()
                inv.return_value(V('(ao)', (self.mms.paths(),)))
            elif method == 'GetStatus':
                inv.return_value(simple_status(PROPS[MODEM]))
            elif method in ('CreateBearer', 'DeleteBearer'):
                # Fixed PDN. We cannot allocate a new bearer or destroy the
                # default one. In particular DeleteBearer is not Disconnect.
                raise PerSimRefused('Unsupported', 'The data bearer is modem-owned')
            elif method == 'Connect' and iface != I + '.Bearer':
                self.connect(*connection_options(args))
                inv.return_value(V('(o)', (BEARER,)))
            elif method == 'Connect':
                self.connect()
                inv.return_value(None)
            elif method == 'Disconnect':
                self._nm_note_close(sender, path, iface, method, args)
                if plane is not None and self.connected():
                    self._data_reconnect = None     # 1E: not a request for recovery or the other SIM
                self.disconnect()
                inv.return_value(None)
            elif method == 'SetCurrentModes':
                allowed, preferred = args.unpack()[0]
                if allowed not in MODES or preferred:
                    raise PerSimRefused('Unsupported', 'Mode pair is not supported')
                self.set_modes(allowed)
                inv.return_value(None)
            else:
                inv.return_dbus_error(I + '.Error.Core.Unsupported', 'Not supported on this modem yet')
        except DataSimRefused:
            inv.return_dbus_error(I + '.Error.Core.WrongState', 'Data unavailable under the current SIM 1 policy')
        except PerSimRefused as e:
            print('SIM-bound request refused:', method, e.error, flush=True)
            inv.return_dbus_error(I + '.Error.Core.' + e.error, str(e))
        except Exception as e:
            # Whitelisted reasons only. Do not log request arguments or arbitrary exception text.
            reason = 'other'
            if method == 'Connect' and type(e) is RuntimeError:
                if e.args == ('the data session is not open yet',):
                    reason = 'data-not-ready'
                elif e.args == ('the firewall could not be set up',):
                    reason = 'firewall'
            import traceback
            where = ' '.join('%d' % f.lineno for f in traceback.extract_tb(e.__traceback__)[-4:])
            print('D-Bus request failed:', type(e).__name__, reason, 'at lines', where, flush=True)
            inv.return_dbus_error(I + '.Error.Core.Failed', 'Modem request failed')

    def emit(self, path, iface, signal, args):
        self.bus.emit_signal(None, path, iface, signal, args)

    def update(self, path, iface, **new):
        cur, changed = PROPS[path][iface], {}
        for k, v in new.items():
            if not cur[k].equal(v):
                cur[k] = changed[k] = v
        if changed and (self.present if path != MODEM2 else self.persim is not None and self.persim.exported()):
            self.emit(path, 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
                      V('(sa{sv}as)', (iface, changed, [])))
        return changed

    def set_present(self, on):
        if not on:
            self.mms.reset()
            self._nm_forget()
            self._withdraw_internet()
            if getattr(self, 'data2', None) is not None:
                self.data2.withdraw()
            self._first_alias_until = None
        if on == self.present:
            return
        if on and not self.modes_done:
            # a choice other than the modem's own (all networks) is given again after each start of the modem
            self.modes_done = True
            try:
                m = int(MODE_FILE.read_text())
                if m != 0x1e:
                    self.set_modes(m, save=False)
            except (OSError, ValueError, RuntimeError):
                pass
        if on:
            if PROPS[MODEM][MM_MODEM]['Sim'].unpack() == SIM:
                self.sim_id = self.export(SIM, MM_SIM, XML[MM_SIM])
            self.ids = [self.export(BEARER, I + '.Bearer', XML[I + '.Bearer'])]
            self.ids += [self.export(MODEM, i, XML[i]) for i in PROPS[MODEM]]
            self.present = True
            for p in (MODEM,):
                self.emit(ROOT, 'org.freedesktop.DBus.ObjectManager', 'InterfacesAdded', V('(oa{sa{sv}})', (p, PROPS[p])))
        else:
            if self.outbox:
                self.sms_abort_queue('Aborted')
            self.cs_query = self.cs_action = None
            self.cs_recheck = False
            self.cs_closing.clear()
            if self.multi_paths or self.multi_draining:
                self.ims_send('multi drop-all')
                self.multi_finish()
            for p in list(self.calls):
                if PROPS[p][I + '.Call']['State'].unpack() != self.TERMINATED:
                    if p == self.volte_path:
                        self.volte_path = None
                        if self.voice_attempts.get(p, (None,))[0] != 'Hangup':
                            self.volte_hangup()
                    self.call_state(p, self.TERMINATED, 6)
            self.audio()
            self.present = False
            if self.authority is not None:
                self.authority.withdraw(0)
                self.authority.withdraw(1)
            for p in (MODEM,):
                self.emit(ROOT, 'org.freedesktop.DBus.ObjectManager', 'InterfacesRemoved', V('(oas)', (p, list(PROPS[p]))))
            if self.sim_id is not None:
                self.bus.unregister_object(self.sim_id)
                self.sim_id = None
            for i in self.ids:
                self.bus.unregister_object(i)
            self.ids = []
        print('modem', 'present' if on else 'gone', flush=True)

    # -- data session: the module opens it by itself, "connect" hands its addresses to NetworkManager
    def connected(self):
        return PROPS[BEARER][I + '.Bearer']['Connected'].unpack()

    def _internet_held(self):
        return (getattr(self, '_data_managed', False) or getattr(self, 'primary_missing', False)
                or getattr(self, '_data_removed_ms', None) is not None)

    def _withdraw_internet(self, *, keep_session=False, state=0):
        # Drop the old public configuration in a single bearer signal. Do not
        # tear down other roles or unregister this stable bearer object.
        self._data_publication_revision = getattr(self, '_data_publication_revision', 0) + 1
        self.data_grants[0] = None
        plane = getattr(self, 'data2', None)
        if plane is not None and self.connected():
            plane.withdrawn_at[0] = time.monotonic()
        if not keep_session:
            self.session = False
        self.bearer_addresses = None
        none = V('a{sv}', {'method': V('u', 0)})
        self.update(BEARER, I + '.Bearer', Connected=V('b', False), Interface=V('s', ''),
                    Ip4Config=none, Ip6Config=none, Properties=V('a{sv}', {}), Stats=V('a{sv}', {}),
                    ProfileId=V('i', -1), ConnectionError=V('(ss)', ('', '')),
                    Suspended=V('b', False), Multiplexed=V('b', False))
        cur = PROPS[MODEM][MM_MODEM]
        paths = [p for p in cur['Bearers'].unpack() if p != BEARER]
        old = cur['State'].unpack()
        changed = {'Bearers': V('ao', paths)}
        if old == CONNECTED:
            changed['State'] = V('i', state)  # 0: unknown until a fresh registration sample
        self.update(MODEM, MM_MODEM, **changed)
        if old == CONNECTED and self.present:
            self.emit(MODEM, MM_MODEM, 'StateChanged', V('(iiu)', (old, state, 0)))

    def _fresh_primary_data(self, s):
        # Only the existing single-SIM path can resume here. After a known
        # removal, ignore a surviving alias until a later PDN establishment.
        if getattr(self, '_data_managed', False) or self.primary_missing:
            return False
        if self._data_removed_ms is None:
            return True
        if getattr(self, 'sim_prev', None) != 'READY' or any(
                s.get(k) != 0 for k in ('stop', 'finished', 'error', 'blocked')):
            return False
        now = time.monotonic_ns() // 1000000
        stamps = [s.get(k) for k in ('t_first', 't_def', 't_act', 't_cfg', 't_up')]
        if not all(type(v) is int and 0 < v < 2**32 for v in stamps):
            return False
        if s.get('pdn') != 5 or s.get('state') not in (2, 6) or not (s.get('registered', 0) > 0):
            return False
        first, define, activate, config, up = stamps
        if not (define <= activate <= config <= up and
                self._data_removed_ms < first + define and first + up + 1 <= now < 2**32):
            return False
        self._data_removed_ms = None
        return True

    def check_data_policy(self):
        for lane, grant in enumerate(self.data_grants):
            if grant is None:
                continue
            try:
                data_grant(self, lane, grant[0], grant)
            except DataSimRefused:
                if lane == 1:
                    self.data2.release()
                else:
                    self._nm_forget()
                    self._data_reconnect = None
                    self._withdraw_internet(keep_session=True, state=REGISTERED)

    def connect(self, roaming=DATA_ANY, ip_type=0):
        # A fresh client request supersedes a prior recovery, even if it
        # fails. Observe the actual active connection again after success.
        if getattr(self, 'data2', None) is not None:
            self.data2.require(0)       # 1E: only on SIM1's settled lane
        elif data_choice() != 0:
            raise DataSimRefused('no matching data modem')
        grant = data_grant(self, 0, roaming, self.data_grants[0])
        if self._internet_held() or not self.session:
            raise DataSimRefused('session not ready')
        (v6, v4), family = select_family(BEARER, ip_type)
        self._nm_forget()
        if subprocess.run(['sh', FIREWALL], check=False).returncode:
            raise RuntimeError('the firewall could not be set up')
        subprocess.run(['ip', 'link', 'set', 'dev', IFACE, 'addrgenmode', 'none'], check=False)
        # DNS64 only for a session without IPv4: with IPv4 (dual stack) its made-up NAT64 addresses would lead nowhere,
        # the operator's DNS (dns4) answers instead
        dns6 = {} if v4 else {'dns%d' % i: V('s', resolver) for i, resolver in enumerate(dns64_resolvers(), 1)}
        if getattr(self, 'data2', None) is not None and data_owner(self._data_lane()) != 0:
            self.data2.refuse(0, 'data SIM changed')
        if session_addresses() != (v6, v4):
            raise DataSimRefused('data session changed')
        self.data_grants[0] = data_grant(self, 0, roaming, grant)
        self._publish_internet(v6, v4, dns6, family)
        print('data session handed over', flush=True)
        self.poll()

    def _publish_internet(self, v6, v4, dns6, family):
        # The caller owns validation. No alias read, link setup, modem command
        # or nested poll is permitted while publishing these properties.
        if not v6 and not v4:
            raise RuntimeError('the data session is not open yet')
        self.bearer_addresses = (v6, v4)
        self.update(BEARER, I + '.Bearer', **bearer_config(v6, v4, dns6, family))
        self.update(BEARER, I + '.Bearer', Connected=V('b', True))
        self.update(MODEM, I + '.Modem', Bearers=V('ao', self.mms.paths()))

    def disconnect(self, poll=True):
        if self._internet_held():
            self._withdraw_internet()
            return
        self.mms.reset()
        self._withdraw_internet(keep_session=True)
        if poll:
            self.poll()

    # -- objects that come and go
    def add(self, kind, props):
        self.n += 1
        path = '%s/%s/%d' % (ROOT, {'Sms': 'SMS'}.get(kind, kind), self.n)     # the object paths of ModemManager
        PROPS[path] = {I + '.' + kind: props}
        self.objects[path] = self.export(path, I + '.' + kind, XML[I + '.' + kind])
        return path

    def remove(self, path):
        self.bus.unregister_object(self.objects.pop(path))
        PROPS.pop(path, None)
        getattr(self, 'voice_attempts', {}).pop(path, None)
        if self.authority is not None:
            self.authority.children.pop(path, None)
        if self.persim is not None:
            self.persim.owner_of.pop(path, None)
            self.persim.created_on0.discard(path)

    # -- calls
    RINGING_OUT, RINGING_IN, ACTIVE, HELD, WAITING, TERMINATED = 2, 3, 4, 5, 6, 7

    @staticmethod
    def write_transaction(text):
        """One submission only, including busy, short and uncertain writes."""
        raw = text.encode('ascii')
        fd = os.open(CALLS, os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
        try:
            if os.write(fd, raw) != len(raw):
                raise OSError('incomplete modem transaction')
        finally:
            os.close(fd)

    def command(self, text):
        # 1C: commands of a SIM2 CS call go to SIM2's port (module n079+: answer1/hangup1, raw1).
        if getattr(self, 'call_lane', 0) == 1:
            if text in ('answer', 'hangup'):
                text += '1'
            elif text.startswith('raw 02') or text.startswith('raw 16'):
                text = 'raw1 ' + text[4:]
        if (text.split(' ', 1)[0] in ('dial', 'dial1', 'answer', 'answer1', 'hangup', 'hangup1')
                or text.startswith(('raw 040101', 'raw1 040101', 'raw 040a02', 'raw1 040a02'))):
            return self.write_transaction(text)
        # Background queries retain the existing bounded busy handling.
        for _ in range(20):
            try:
                with open(CALLS, 'w') as f:
                    f.write(text)
                return
            except OSError as e:
                if e.errno != 16:           # busy: the previous command is on its way
                    raise
                time.sleep(0.02)
        raise RuntimeError('the modem is busy')

    # D14 keys are scoped to one IMS child. They are never ordinary call identifiers.
    def multi_bind(self, proc):
        self.multi_owner = proc
        self.ims_dial_serial, self.ims_dial_key = 0, None
        self.multi_live = False
        self.multi_serial = 0
        self.multi_paths = {}
        self.multi_closing = set()
        self.multi_manual = set()
        self.multi_pending = None
        self.multi_draining = False
        if proc is not None and self.ims_multi_enabled:
            self.multi_live = self.ims_send('multi enable')
        self.multi_ready = False

    def multi_state(self, path):
        return PROPS[path][I + '.Call']['State'].unpack() if path in self.calls else self.TERMINATED

    def multi_key(self, path):
        return next((key for key, value in self.multi_paths.items() if path == value), None)

    def is_ims_call(self, path):
        return bool(path and (path == self.volte_path or self.multi_key(path)))

    def multi_target(self, *states):
        for state in states:
            for path in self.multi_paths.values():
                if self.multi_state(path) == state:
                    return path

    def multi_tones_off(self, path):
        if path and self.dtmf_path == path:
            self.dtmf = []
            if not self.dtmf_on:
                self.dtmf_path = None

    def multi_sync(self):
        self.volte_path = self.multi_target(self.ACTIVE, self.WAITING, self.HELD)

    def multi_can_hold(self, path):
        if not (self.multi_key(path) and self.multi_ready and self.multi_owner is self.ims_proc
                and self.present and self.ims_registered and not self.ims_stopping
                and not self.multi_closing and not self.multi_pending and not self.multi_draining):
            return False
        states = sorted(self.multi_state(p) for p in self.multi_paths.values())
        return states in ([self.ACTIVE], [self.HELD], [self.ACTIVE, self.HELD])

    def multi_publish(self):
        for path in self.multi_paths.values():
            if path in self.calls:
                self.update(path, I + '.Call', A22xCanHold=V('b', self.multi_can_hold(path)))

    def multi_set_held(self, path, held):
        if type(held) is not bool or not self.multi_can_hold(path):
            raise RuntimeError('IMS hold unavailable')
        state = self.multi_state(path)
        if held == (state == self.HELD):
            return
        if held:
            other = self.multi_target(self.HELD)
            if other:
                self.multi_control('accept', other)
            else:
                self.multi_control('hold', path)
        else:
            self.multi_control('accept', path)

    def multi_observe(self, message):
        if not (self.multi_live and self.ims_proc is not None and self.multi_owner is self.ims_proc):
            return
        if message == 'ready' and not self.ims_stopping:
            self.multi_ready = True
            return
        if not self.multi_ready:
            return
        if message == 'done':
            # An outgoing primary hands ownership to the group only after active.
            if self.ims_dial_key and not (self.multi_paths or self.multi_draining or
                                          self.ims_pending_end and self.ims_dial_active):
                return
            self.ims_dial_key = None
            # A local hangup can cross the first multi active event before
            # any leg has been bound. Do not retain the legacy hangup latch.
            self.ims_pending_end = False
            self.multi_finish()
            return
        match = re.fullmatch(r'([12]-([1-9][0-9]{0,17})) (waiting|held|active|ended|failed)(?: ([^ \r\n]{1,48}))?', message)
        if not match:
            return
        key, serial, event, data = match.groups()
        data = data or ''
        serial = int(serial)
        path = self.multi_paths.get(key)
        if not path:
            if (self.multi_draining or self.ims_stopping or self.ims_pending_end or not self.present
                    or serial <= self.multi_serial or any(k[0] == key[0] for k in self.multi_paths)):
                return
            if event == 'active' and not self.multi_paths and self.multi_state(self.volte_path) == self.ACTIVE:
                self.multi_paths[key] = self.volte_path
            elif (event == 'waiting' and len(self.multi_paths) == 1 and self.multi_target(self.ACTIVE, self.HELD)
                  and self.ims_registered):
                number = data if re.fullmatch(r'\+?[0-9]{1,32}', data) else ''
                path = self.call_add(1, number, lane=getattr(self, 'ims_proc_lane', 0))
                self.multi_paths[key] = path
                self.call_state(path, self.WAITING, 2)
                self.announce(path)
            else:
                return
            self.multi_serial = serial
            return
        state = self.multi_state(path)
        if event == 'ended':
            self.multi_paths.pop(key)
            self.multi_closing.discard(key)
            self.multi_manual.discard(key)
            self.multi_tones_off(path)
            if self.multi_pending == key:
                self.multi_pending = None
            self.multi_draining = self.multi_draining or not self.multi_paths
            self.multi_sync()
            remaining = self.multi_key(self.multi_target(self.HELD))
            if remaining and remaining not in self.multi_manual and not self.multi_draining:
                self.multi_pending = remaining
            if state != self.TERMINATED:
                self.call_state(path, self.TERMINATED, 5 if data == 'busy' else
                                6 if data.startswith('failed') else 4)
        elif event == 'failed':
            if self.multi_pending == key:
                self.multi_pending = None
                self.audio()
        elif event == 'held' and state == self.ACTIVE:
            self.multi_tones_off(path)
            if data == 'manual':
                self.multi_manual.add(key)
                if self.multi_pending == key:
                    self.multi_pending = None
            elif len(self.multi_paths) == 1:
                # The waiting dialog vanished while the hold was in flight.
                self.multi_pending = key
            self.call_state(path, self.HELD, 3)
            self.multi_sync()
        elif (event == 'active' and state in (self.HELD, self.WAITING) and
              key not in self.multi_closing and not self.multi_target(self.ACTIVE)):
            self.volte_path = path
            self.multi_manual.discard(key)
            self.multi_pending = None
            self.call_state(path, self.ACTIVE, 3)

    def multi_finish(self):
        if not self.multi_paths and not self.multi_draining:
            return
        # Retain IMS ownership until every dialog is down. Neither the CS controls
        # nor the speaker helper should be toggled in the middle of this batch.
        for path in self.multi_paths.values():
            self.multi_tones_off(path)
            if self.multi_state(path) != self.TERMINATED:
                self.call_state(path, self.TERMINATED, 6, batch=True)
        self.multi_paths.clear()
        self.multi_closing.clear()
        self.multi_manual.clear()
        self.multi_pending = None
        self.multi_draining = False
        self.ims_pending_end = False
        self.volte_path = None
        self.audio()

    def multi_control(self, action, path):
        key = self.multi_key(path)
        if not (key and self.multi_owner is self.ims_proc and self.multi_ready and not self.ims_stopping):
            raise RuntimeError('IMS call no longer available')
        if key in self.multi_closing:
            if action == 'drop':
                return
            raise RuntimeError('IMS call closing')
        if action in ('accept', 'replace'):
            if self.multi_pending or self.multi_state(path) not in (self.WAITING, self.HELD):
                raise RuntimeError('IMS switch unavailable')
            if not self.ims_registered:
                raise RuntimeError('IMS registration unavailable')
            self.require_local_audio()
        if action == 'hold' and (not self.multi_can_hold(path) or self.multi_state(path) != self.ACTIVE):
            raise RuntimeError('IMS hold unavailable')
        if not self.ims_send('multi ' + action + ' ' + key):
            raise RuntimeError('IMS controller unavailable')
        if action == 'drop':
            self.multi_closing.add(key)
            self.multi_tones_off(path)
        else:
            self.multi_tones_off(self.multi_target(self.ACTIVE))
            self.multi_pending = key
        self.multi_publish()
        if self.multi_state(path) == self.WAITING:
            self.audio()

    def call_state(self, path, state, reason, *, batch=False):
        old = PROPS[path][I + '.Call']['State'].unpack()
        if old == state:
            return
        if state == self.TERMINATED:
            self.update(path, I + '.Call', A22xCanHold=V('b', False))
        if old == self.ACTIVE and self.dtmf_path == path:
            self.dtmf, self.dtmf_path = [], None   # never carry queued tones over a hold or swap
        self.update(path, I + '.Call', State=V('i', state), StateReason=V('i', reason))
        self.emit(path, I + '.Call', 'StateChanged', V('(iiu)', (old, state, reason)))
        if not batch:
            self.cs_hold_capabilities()
            self.audio()

    def call_add(self, direction, number='', *, lane=None, gen=None):
        if not self.call_current():
            # Old delayed probes and releases must not cross into a new call.
            self.voice_attempts = {}
            self.cs_action = self.cs_query = None
            self.cs_recheck = False
            self.cs_closing.clear()
        path = self.add('Call', dict(CALL_PROPS, Direction=V('i', direction), Number=V('s', number)))
        self.calls[path] = None             # the modem's call number, once known
        if self.persim is not None:
            # D18: the SIM that announced (or was asked to place) the call owns it for its whole life.
            lane = getattr(self, 'call_lane', 0) if lane is None else lane
            self.persim.own(path, lane, self.persim.token(lane) if gen is None else gen)
            self.persim.publish_calls()
            return path
        self.update(MODEM, I + '.Modem.Voice', Calls=V('ao', list(self.calls)))
        return path

    def call_current(self):
        if self.multi_paths:
            current = self.multi_target(self.ACTIVE, self.WAITING, self.HELD)
            if current:
                return current
        for p in self.calls:
            if PROPS[p][I + '.Call']['State'].unpack() != self.TERMINATED:
                return p

    def ims_owns_voice(self):
        return bool(self.volte_path or self.multi_paths or self.multi_draining)

    def cs_admit(self):
        return self.cs_enabled

    @staticmethod
    def call_value(path, key='State'):
        return PROPS[path][I + '.Call'][key].unpack()

    def call_live(self):
        """Only started, ordinary calls. A D-Bus CreateCall is not a modem call yet."""
        return [p for p in self.calls if not self.is_ims_call(p)
                and self.call_value(p) not in (0, self.TERMINATED)]

    def call_by_id(self, n):
        return next((p for p in self.call_live() if self.calls[p] == n), None)

    def cs_hold_capabilities(self):
        """A Hold button must never implicitly answer an arriving waiting call."""
        live = self.call_live()
        allowed = sorted(self.call_value(p) for p in live) in (
            [self.ACTIVE], [self.HELD], [self.ACTIVE, self.HELD])
        enabled = (self.present and allowed and not self.ims_owns_voice() and self.cs_action is None
                   and self.cs_query is None and not self.cs_closing and self.cs_admit())
        for path in live:
            self.update(path, I + '.Call', A22xCanHold=V('b', enabled))

    def ask_list(self, action=None, retry=True):
        live = self.call_live()
        if (not self.present or self.ims_owns_voice() or not live or self.cs_query is not None
                or (action is not None and action is not self.cs_action)):
            return False
        try:
            self.command('raw 020602')
        except (OSError, RuntimeError) as e:
            print('call list:', type(e).__name__, flush=True)
            if retry:
                # Retry only the read and only for this set of call objects.
                GLib.timeout_add(400, self.cs_retry_list, tuple(live))
            else:
                self.cs_closing.clear()
                self.cs_hold_capabilities()
            return False
        self.cs_query = query = tuple(live)
        self.cs_hold_capabilities()
        GLib.timeout_add(1200, self.cs_query_expired, query, retry)
        return False

    def cs_retry_list(self, paths):
        if tuple(self.call_live()) == paths:
            self.ask_list(retry=False)
        return False

    def cs_query_expired(self, query, retry):
        if self.cs_query is query:
            self.cs_query = None
            self.cs_recheck = False
            if retry:
                # If a release raced the read, query only the remaining live call(s).
                if tuple(self.call_live()) == query:
                    self.cs_retry_list(query)
                elif any(p in self.call_live() for p in query):
                    self.ask_list(retry=False)
            elif self.cs_closing:
                # The remaining leg of HangupAll must not run on a later unrelated reply.
                self.cs_closing.clear()
            self.cs_hold_capabilities()
        return False

    def manage(self, code, path=None):
        """IPC_SS_MANAGE_CALL (0C07 SET). One command, then read the modem's actual states."""
        live = self.call_live()
        states = sorted(self.call_value(p) for p in live)
        pair = states in ([self.ACTIVE, self.HELD], [self.ACTIVE, self.WAITING])
        allowed = {1: states == [self.ACTIVE, self.WAITING],
                   2: pair,
                   3: pair and path in live and self.calls.get(path) is not None,
                   4: pair or states in ([self.ACTIVE], [self.HELD])}
        if (not self.present or self.ims_owns_voice() or not allowed.get(code, False)
                or not self.cs_admit()):
            raise RuntimeError('incompatible ordinary call states')
        if self.cs_action is not None or self.cs_query is not None or self.cs_closing:
            raise RuntimeError('call management already pending')
        # A hold of the current single call may finish on the current route.
        # Answer, swap and resume require the previous HFP route to be closed.
        if code == 2 or (code == 4 and states != [self.ACTIVE]):
            self.require_local_audio()
        n = self.calls[path] if code == 3 else 0xff
        # A queued DTMF sequence belongs to the old conversation.
        if self.dtmf_on:
            raise RuntimeError('wait for the current key tone to finish')
        self.dtmf, self.dtmf_path = [], None
        try:
            self.cs_floor = self._sec_head()
        except OSError:
            # No trustworthy boundary. Use the already scheduled CALL_LIST
            # read and keep any older generic response out of this action.
            self.cs_floor = None
        self.command('raw 0c0703' + bytes([code, n, 0]).hex() + '00' * 82)
        self.cs_action = action = (object(), {p: self.call_value(p) for p in live})
        self._radio_deadline()
        self.cs_hold_capabilities()
        GLib.timeout_add(800, self.ask_list, action)
        GLib.timeout_add(3000, self.cs_action_expired, action)

    def cs_action_expired(self, action):
        if action is self.cs_action:
            # Never repeat a state-changing operation. A second swap would undo the first.
            self.cs_action = None
            self.cs_closing.clear()
            self.ask_list()
            self.cs_hold_capabilities()
        return False

    def cs_verdict(self, code):
        if code != 0x8000 and self.cs_action and self.call_live() and not self.ims_owns_voice():
            print('call management refused by the modem: %04x' % code, flush=True)
            self.cs_action = None
            self.cs_closing.clear()
            self.ask_list()
            self.cs_hold_capabilities()

    def cs_changed(self, *, from_list=False):
        live = self.call_live()
        if not live:
            self.cs_query = self.cs_action = None
            self.cs_recheck = False
            self.cs_closing.clear()
            return
        if self.cs_query and not any(p in live for p in self.cs_query):
            self.cs_query = None
            self.cs_recheck = False
        if self.cs_action and self.cs_action[1] != {p: self.call_value(p) for p in live}:
            self.cs_action = None
        if self.cs_closing and not self.cs_action:
            if not from_list:
                # A release indication can race a new waiting caller. Confirm the survivor first.
                self.ask_list()
                return
            expected, self.cs_closing = self.cs_closing, {}
            # The second leg of HangupAll only targets the original surviving object.
            if len(live) == 1 and live[0] in expected and self.calls[live[0]] == expected[live[0]]:
                self.hangup_call(live[0], method='HangupAll')

    @staticmethod
    def cs_list_rows(d):
        """Validate a whole 0206 reply before publishing anything. The ring may truncate it."""
        if not d or d[0] > 2:
            return None
        entries, at = {}, 1
        for _ in range(d[0]):
            if at + 8 > len(d):
                return None
            ident, raw_dir, state, conference, size, ton = d[at+2:at+8]
            at += 8
            if (ident in entries or ident == 0xff or raw_dir not in (0, 1)
                    or conference or state not in range(1, 8) or at + size > len(d)):
                return None
            raw = d[at:at+size].rstrip(b'\0')
            number = raw.decode('ascii') if re.fullmatch(rb'\+?[0-9*#]+', raw) else ''
            if ton == 0x10 and number and not number.startswith('+'):
                number = '+' + number
            # RX 0206/2, DZC3 IpcRxCallList: isMT = (row[3] != 1).
            # Keep the existing 0/1 input limit. IMS TX 0206/3 uses a separate encoding.
            entries[ident] = (raw_dir != 1, state, number)
            at += size
        if at != len(d):
            return None
        return entries

    def cs_list(self, d):
        pending = self.cs_query
        try:
            self.cs_apply_list(d)
        finally:
            if pending is not None and self.cs_query is None and self.cs_recheck:
                self.cs_recheck = False
                if len(self.call_live()) == 1:
                    self.ask_list()
            self.cs_hold_capabilities()

    def cs_apply_list(self, d):
        live = self.call_live()
        if not live or self.ims_owns_voice() or not self.present:
            return
        rows = self.cs_list_rows(d)
        if rows is None:
            return
        query = self.cs_query
        if query is not None and tuple(live) != query:
            # A 0205 end after the request invalidates its snapshot. A late
            # 0206 must not recreate the old waiter or hide a new caller.
            self.cs_query = None
            self.cs_recheck = True
            return
        solicited = query is not None and any(p in live for p in query)
        # A terminal row counts as an absence only for a matching live call.
        # Dropping it earlier could confirm a release or advance HangupAll
        # even when the modem's direction contradicts the current binding.
        for ident, (incoming, state, _) in tuple(rows.items()):
            if state == 7:
                path = self.call_by_id(ident)
                if path is None or (self.call_value(path, 'Direction') == 1) != incoming:
                    return
                del rows[ident]
        # A table fully determines a transition. A truncated or ambiguous table determines none.
        mapped, fresh = {}, []
        for ident, (incoming, state, number) in rows.items():
            if (state in (5, 6) and not incoming) or (state in (3, 4) and incoming):
                return
            path = self.call_by_id(ident)
            if path is None:
                free = [p for p in live if self.calls[p] is None and p not in mapped
                        and (self.call_value(p, 'Direction') == 1) == incoming
                        and (state not in (5, 6) or self.call_value(p) in (self.RINGING_IN, self.WAITING))]
                if len(free) == 1:
                    path = free[0]
            if path is None:
                if incoming and state in (5, 6) and solicited:
                    fresh.append((ident, number))
                    continue
                return
            if ((self.call_value(path, 'Direction') == 1) != incoming
                    or (incoming and number and self.call_value(path, 'Number') not in ('', number))):
                return
            old = self.call_value(path)
            if (old in (self.ACTIVE, self.HELD) and state not in (1, 2)):
                return
            target = {1: self.ACTIVE, 2: self.HELD, 3: 1, 4: self.RINGING_OUT,
                      5: self.RINGING_IN if len(rows) == 1 else self.WAITING,
                      6: self.WAITING if len(rows) > 1 else self.RINGING_IN}[state]
            mapped[path] = (ident, target, number)
        absent = [p for p in live if p not in mapped]
        if absent and (not (solicited or self.cs_action) or any(self.calls[p] is None for p in absent)):
            return
        states = sorted([s for _, s, _ in mapped.values()] + [self.WAITING] * len(fresh))
        if len(states) > 1 and states not in ([self.ACTIVE, self.HELD], [self.ACTIVE, self.WAITING]):
            return
        if fresh and (len(fresh) > 1 or absent or not self.cs_admit()):
            return
        self.cs_query = None
        for p in absent:
            self.call_state(p, self.TERMINATED, 4, batch=True)
        # Publish held before active. Reevaluate the audio route only once, after both updates.
        for path, (ident, state, number) in sorted(mapped.items(), key=lambda item: item[1][1] == self.ACTIVE):
            self.calls[path] = ident
            if not self.call_value(path, 'Number') and number:
                self.update(path, I + '.Call', Number=V('s', number))
            self.call_state(path, state, {self.ACTIVE: 3, self.WAITING: 2, self.RINGING_IN: 2}.get(state, 0), batch=True)
            self.announce(path)
        if fresh:
            ident, number = fresh[0]
            path = self.call_add(1, number)
            self.calls[path] = ident
            self.call_state(path, self.WAITING, 2, batch=True)
            self.announce(path)
        self.audio()
        self.cs_changed(from_list=True)

    @staticmethod
    def _stop_proc(proc, timeout=2.5):
        """Ends a helper and waits for it, so that the next one does not overlap it. a22x-voice switches the speech
        path off when it is told to end (it waits up to 1 s for the modem's answer): killed only if it hangs."""
        if not proc:
            return
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()

    def send_dtmf(self, path, tones):
        """Key tones in the active ordinary call, one after the other (GNOME Calls sends one per key press)."""
        if self.cs_action and not self.is_ims_call(path):
            raise RuntimeError('call management pending')
        if PROPS[path][I + '.Call']['State'].unpack() != self.ACTIVE:
            raise RuntimeError('the call is not active')
        if self.multi_key(path) and (self.multi_pending or self.multi_key(path) in self.multi_closing):
            raise RuntimeError('IMS call is switching')
        if self.is_ims_call(path) and VOLTE_DTMF is None:
            raise RuntimeError('key tones over VoLTE are not supported yet')
        tones = tones.upper()
        if not tones or any(c not in DTMF_TONES for c in tones):
            raise RuntimeError('key tones are 0-9, *, #, A-D')
        if self.dtmf_path != path:
            self.dtmf = []
        self.dtmf_path = path
        self.dtmf += list(tones)
        if not self.dtmf_on and len(self.dtmf) == len(tones):     # nothing playing: start now
            self.dtmf_next()

    def dtmf_next(self):
        path = self.dtmf_path
        if not self.dtmf or path not in self.calls or PROPS[path][I + '.Call']['State'].unpack() != self.ACTIVE:
            self.dtmf, self.dtmf_path = [], None
            return False
        tone = self.dtmf.pop(0)
        volte = self.is_ims_call(path)
        try:
            if volte:
                self.command('raw 160401' + bytes([0, DTMF_TONES.index(tone), VOLTE_DTMF[0], VOLTE_DTMF[1]]).hex())
            else:
                self.command('raw 02080301%02x' % ord(tone))
        except (OSError, RuntimeError) as e:
            print('key tone:', type(e).__name__, flush=True)
            self.dtmf, self.dtmf_path = [], None
            return False
        self.dtmf_on = 'volte' if volte else 'cs'
        self.dtmf_code = DTMF_TONES.index(tone)
        GLib.timeout_add(DTMF_ON, self.dtmf_stop)
        return False

    def dtmf_stop(self):
        """Always sent after a start, also when the call has ended meanwhile: a tone is never left sounding."""
        try:
            if self.dtmf_on != 'volte':                     # a VoLTE tone ends by itself
                self.command('raw 0208030200')
        except (OSError, RuntimeError) as e:
            print('key tone stop:', type(e).__name__, flush=True)
        self.dtmf_on = False
        if self.dtmf:
            GLib.timeout_add(DTMF_GAP, self.dtmf_next)
        else:
            self.dtmf_path = None
        return False

    HFP_HF = '0000111e-0000-1000-8000-00805f9b34fb'

    def hfp_headset_connected(self):
        """A connected Bluetooth device offering the Hands-Free role (headset, car kit)."""
        try:
            reply = self.bus.call_sync('org.bluez', '/', 'org.freedesktop.DBus.ObjectManager', 'GetManagedObjects',
                                       None, GLib.VariantType('(a{oa{sa{sv}}})'), Gio.DBusCallFlags.NONE, 1000, None)
        except GLib.Error:
            return False
        for ifaces in reply.unpack()[0].values():
            dev = ifaces.get('org.bluez.Device1') or {}
            if dev.get('Connected') and self.HFP_HF in [str(u).lower() for u in dev.get('UUIDs', [])]:
                return True
        return False

    def bt_auto(self):
        """Route a call to a connected hands-free headset once it is answered/connected, as phones do.
        One automatic request per call; an explicit SetBluetooth(false) afterwards is respected.
        A22X_BT_AUTO=0 disables it."""
        if os.environ.get('A22X_BT_AUTO', '1') != '1' or not getattr(self, 'bus', None):
            return
        paths = [p for p in self.calls if self.call_value(p) != self.TERMINATED]
        if len(paths) != 1 or self.call_value(paths[0]) != self.ACTIVE:
            return
        path, now = paths[0], time.monotonic()
        if getattr(self, 'bt_auto_path', None) == path or now < getattr(self, 'bt_auto_next', 0):
            return
        if (not self.voice or self.voice.poll() is not None or getattr(self, 'bt_request', None)
                or getattr(self, 'bt_releasing', None) or PROPS[ROOT][CA]['BluetoothBlocked'].unpack()
                or PROPS[ROOT][CA]['Speaker'].unpack()):
            return
        self.bt_auto_next = now + 3          # a headset may still connect during the call
        if not self.hfp_headset_connected():
            return
        self.bt_auto_path = path
        ok = self.call_audio('SetBluetooth', True)
        print('call audio: Bluetooth headset selected automatically' if ok else
              'call audio: automatic Bluetooth request refused', flush=True)

    def require_local_audio(self):
        # Consume an acknowledgement already published between poll ticks.
        # A second caller must not inherit the previous caller's open SCO path.
        self.bluetooth_poll()
        if (self.bt_request or self.bt_releasing or PROPS[ROOT][CA]['BluetoothBlocked'].unpack()):
            raise RuntimeError('Bluetooth audio release not confirmed')

    def call_audio(self, method, on):
        """Speaker or microphone of the call (GNOME Calls' buttons through a22x-callaudio); a22x-voice follows."""
        props = PROPS[ROOT][CA]
        speaker, mute = props['Speaker'].unpack(), props['Mute'].unpack()
        previous = dict(props)
        transaction = (getattr(self, 'bt_request', None), getattr(self, 'bt_releasing', None),
                       getattr(self, 'bt_since', 0), getattr(self, 'bt_attempted', False))
        if method == 'SetBluetooth':
            # The request is asynchronous. Status is confirmed by a22x-voice.
            if on:
                if (props['BluetoothBlocked'].unpack() or self.bt_releasing or self.cs_action
                        or self.cs_closing or self.multi_pending or self.multi_closing or self.multi_draining):
                    return False
                paths = [p for p in self.calls if PROPS[p][I + '.Call']['State'].unpack() != self.TERMINATED]
                if (len(paths) != 1 or PROPS[paths[0]][I + '.Call']['State'].unpack() != self.ACTIVE or
                        not self.voice or self.voice.poll() is not None):
                    return False
                if self.bt_request is not None:
                    return True
                self.bt_request = str(time.monotonic_ns())
                self.bt_attempted = True
                self.bt_since = time.monotonic()
                speaker = False
            else:
                self.bluetooth_clear(wait=True)
            self.update(ROOT, CA, BluetoothRequested=V('b', bool(on)), BluetoothActive=V('b', False))
        elif method == 'SetSpeaker':
            speaker = bool(on)
            if speaker:
                self.bluetooth_clear(wait=True)
        elif method == 'SetMute':
            mute = bool(on)
        else:
            raise RuntimeError('not supported')
        self.update(ROOT, CA, Speaker=V('b', speaker), Mute=V('b', mute))
        if not self.voice_ctl():
            self.bt_request, self.bt_releasing, self.bt_since, self.bt_attempted = transaction
            self.update(ROOT, CA, **previous)
            return False
        print('call audio:', 'speaker' if speaker else 'Bluetooth requested' if self.bt_request else 'earpiece', 'muted' if mute else 'microphone on', flush=True)
        return True

    def bluetooth_clear(self, wait=False):
        if not wait:
            self.bt_releasing = self.bt_confirming = None
        elif getattr(self, 'bt_request', None):
            self.bt_releasing = self.bt_request
            self.bt_since = time.monotonic()
        self.bt_request = None
        if 'BluetoothRequested' in PROPS[ROOT][CA]:
            self.update(ROOT, CA, BluetoothRequested=V('b', False), BluetoothActive=V('b', False))

    def bluetooth_poll(self):
        token = getattr(self, 'bt_request', None) or getattr(self, 'bt_releasing', None)
        if not token:
            return
        # An exiting owner may publish its final status immediately before exit.
        exited = not self.voice or self.voice.poll() is not None
        try:
            value = Path(BT_STATUS).read_text().strip()
        except (OSError, UnicodeError):
            value = ''
        # Process exit alone does not confirm the PCM routes were removed.
        if exited and value != token + ' reverted':
            value = token + ' blocked'
        if value == token + ' active' and self.bt_request:
            self.update(ROOT, CA, BluetoothActive=V('b', True))
        elif (value in (token + ' reverted', token + ' blocked') or
              (self.bt_releasing and time.monotonic() - self.bt_since > 11)):
            if value == token + ' blocked' or (self.bt_releasing and value != token + ' reverted'):
                self.update(ROOT, CA, BluetoothBlocked=V('b', True))
            self.bluetooth_clear()
            self.voice_ctl()
        else:
            # Missing status cannot prove that the live voice owner released SCO.
            if self.bt_request and time.monotonic() - self.bt_since > 11:
                self.bluetooth_clear(wait=True)
            if not self.bt_releasing or self.bt_confirming == token:
                return
            # Both edges may occur before the voice owner's first control tick.
            # Ask that same owner for an explicit, generation-bound local ACK.
            self.bt_confirming = token
            if not self.voice_ctl():
                self.bt_confirming = None

    def voice_ctl(self):
        """The control file a22x-voice reads; none means earpiece and microphone on."""
        props = PROPS[ROOT][CA]
        speaker, mute = props['Speaker'].unpack(), props['Mute'].unpack()
        try:
            token = getattr(self, 'bt_request', None)
            release = getattr(self, 'bt_confirming', None)
            if not speaker and not mute and not token and not release:
                if os.path.exists(VOICE_CTL):
                    os.unlink(VOICE_CTL)
                return True
            tmp = VOICE_CTL + '.new'
            with open(tmp, 'w') as f:
                route = 'speaker' if speaker else 'bluetooth' if token else 'earpiece'
                f.write('route=%s\nmute=%d\n' % (route, mute))
                if token:
                    f.write('bt=%s\n' % token)
                elif release:
                    f.write('bt_release=%s\n' % release)
            os.replace(tmp, VOICE_CTL)
            return True
        except OSError as e:
            print('call audio:', type(e).__name__, flush=True)
            return False

    def audio(self):
        """Sound while a call is active or its tones are heard; no sleep during a call."""
        path = next((p for p in self.calls if self.call_value(p) in (self.ACTIVE, self.RINGING_OUT)),
                    self.call_current())
        if not path:
            self.bluetooth_clear()
            if 'BluetoothBlocked' in PROPS[ROOT][CA]:
                self.update(ROOT, CA, BluetoothBlocked=V('b', False))
            # after the call: earpiece and microphone again for the next one
            props = PROPS[ROOT][CA]
            if props['Speaker'].unpack() or props['Mute'].unpack() or os.path.exists(VOICE_CTL):
                self.update(ROOT, CA, Speaker=V('b', False), Mute=V('b', False))
                self.voice_ctl()
        state = PROPS[path][I + '.Call']['State'].unpack() if path else self.TERMINATED
        if getattr(self, 'bt_request', None) and (state != self.ACTIVE or
                sum(PROPS[p][I + '.Call']['State'].unpack() != self.TERMINATED for p in self.calls) != 1):
            self.bluetooth_clear(wait=True)
            self.voice_ctl()
        # a VoLTE call has the speech path on before it is signalled, as stock does
        talk = state in (self.RINGING_OUT, self.ACTIVE) or (state == 1 and path == self.volte_path)
        # a VoLTE call that rings at the other side has no sound of the network yet (the modem's media starts with the
        # answer): the ringing tone is played locally meanwhile
        self.tone(path is not None and path == self.volte_path and state == self.RINGING_OUT)
        # Keep the existing speech helper while the IMS service switches
        # its single confirmed media channel. It has already muted the peer.
        if self.multi_target(self.HELD) and self.voice:
            talk = True
        if (state == self.WAITING and self.multi_pending and self.multi_key(path) == self.multi_pending
                and self.multi_pending not in self.multi_closing):
            # Replacement or an explicit answer after the original caller left.
            # Prepare speech before the waiting caller's final ACK, as on D13.
            talk = True
        if talk and not self.voice:
            # An unsolicited active list can arrive before the next status poll.
            # Finish the old release before a new helper can acknowledge it.
            self.bluetooth_poll()
            if not PROPS[ROOT][CA]['BluetoothBlocked'].unpack():
                with open('/run/a22x-voice.txt', 'w') as out:
                    self.voice = subprocess.Popen([VOICE, 'run', 'earpiece'], stdout=out, stderr=subprocess.STDOUT)
        elif not talk and self.voice:
            proc, self.voice = self.voice, None
            # The Bluetooth worker also closes both PCMs and four crosspoints.
            if getattr(self, 'bt_attempted', False):
                self._stop_proc(proc, timeout=7.5)
                self.bt_attempted = False
            else:
                self._stop_proc(proc)
        if path and not self.awake:
            self.awake = subprocess.Popen(['systemd-inhibit', '--what=sleep:idle', '--who=A22x', '--why=call', '--mode=block',
                                           'sleep', 'infinity'])
        elif not path and self.awake:
            proc, self.awake = self.awake, None
            self._stop_proc(proc, timeout=0.5)

    def tone(self, on):
        try:
            if on:
                with open(VOICE_TONE, 'w') as f:
                    f.write('ringback\n')
            elif os.path.exists(VOICE_TONE):
                os.unlink(VOICE_TONE)
        except OSError as e:
            print('ringing tone:', type(e).__name__, flush=True)

    def hangup_call(self, path, *, method='internal'):
        if path not in self.calls:
            return
        state = PROPS[path][I + '.Call']['State'].unpack()
        print('call end D-Bus', method, 'state', state, 'ims_path', path == self.volte_path,
              'mono_ms', time.monotonic_ns() // 1000000, flush=True)
        if state == self.TERMINATED:
            if path == self.volte_path:
                self.volte_path = None
            return
        if state == 0 and path in self.voice_attempts:
            # A failed Start handoff may have reached the modem. Releasing
            # an ordinary unsent draft would make a second dial possible.
            raise PerSimRefused('WrongState', 'outgoing call state is unresolved')
        lane = self.voice_lane(path) if state else None
        if self.multi_key(path):
            self.multi_control('drop', path)
            return
        if path == self.volte_path:
            self.claim_voice(path, 'Hangup')
            if not self.volte_hangup():
                raise RuntimeError('IMS release unconfirmed')
            self.volte_path = None
        elif len(self.call_live()) > 1:
            if state == self.WAITING:
                self.manage(1)
            else:
                self.manage(3, path)
            return   # a failed release must not delete an ongoing call
        elif state != 0:
            self.claim_voice(path, 'Hangup')
            if lane is not None:
                self.call_lane = lane
            self.command('hangup')
        self.call_state(path, self.TERMINATED, 4)

    voice_clock = staticmethod(lambda: time.clock_gettime(time.CLOCK_BOOTTIME))

    def voice_lane(self, path):
        if self.persim is None:
            return None
        lane, gen = self.persim.owner_of.get(path, (None, None))
        if lane not in (0, 1) or gen is None:
            raise PerSimRefused('WrongState', 'missing call owner')
        self.persim.require(lane, gen)
        return lane

    def claim_voice(self, path, method):
        """Hold an action until the call ends. Time passing cannot authorize another write."""
        if not self.owns_bus_name or not self.present or self.blocked:
            raise PerSimRefused('WrongState', 'radio is unavailable')
        old = self.voice_attempts.get(path)
        now = self.voice_clock()
        # A caller may still end a call while an answer or dial is pending.
        if old is not None and not (method == 'Hangup' and old[0] != method):
            if old[0] == method and now < old[1]:
                raise PerSimRefused('InProgress', 'call action is pending')
            raise PerSimRefused('WrongState', 'call action was already attempted')
        self.voice_attempts[path] = (method, now + 30.0)

    def voice_call(self, path, iface, method, args):
        if iface == I + '.Call':
            if path not in self.calls or path not in PROPS:
                raise PerSimRefused('NotFound', 'unknown call')
            state = PROPS[path][iface]['State'].unpack()
            if method == 'Start':
                if self.call_value(path, 'Direction') != 2:
                    raise PerSimRefused('WrongState', 'only outgoing calls may be started')
                if state in (1, self.RINGING_OUT) and self.call_current() == path:   # dialing or ringing-out
                    # A second Start while dialing is an idempotent no-op.
                    return None
                if state != 0 or self.call_current() != path or self.ims_owns_voice():
                    raise PerSimRefused('WrongState', 'call already started')
                if self.persim is not None:
                    self.persim.start_call(path)    # D18: the call's own SIM, whatever voice-sim says
                else:
                    self.claim_voice(path, 'Start')
                    if self.voice_sim2():
                        # VoLTE or CS on the same slot.
                        print('SIM2 outgoing call', flush=True)
                        if not (getattr(self, 'ims_proc_lane', 0) == 1 and self.volte_start(path)):
                            self.call_lane = 1
                            self.command('dial1 ' + PROPS[path][iface]['Number'].unpack())
                    elif getattr(self, 'ims_proc_lane', 0) == 1 or not self.volte_start(path):
                        self.call_lane = 0
                        self.command('dial ' + PROPS[path][iface]['Number'].unpack())
                self.call_state(path, 1, 1)
            elif method == 'Accept':
                if state not in (self.RINGING_IN, self.WAITING) or self.call_value(path, 'Direction') != 1:
                    raise PerSimRefused('WrongState', 'no incoming call to answer')
                lane = self.voice_lane(path)
                if self.multi_key(path):
                    self.multi_control('accept', path)
                elif path == self.volte_path:
                    self.claim_voice(path, method)
                    if state != self.RINGING_IN or not self.ims_send('answer'):
                        raise RuntimeError('IMS call cannot be answered')
                elif state == self.WAITING:
                    self.manage(4)
                elif state == self.RINGING_IN and not self.ims_owns_voice() and self.call_live() == [path]:
                    self.claim_voice(path, method)
                    if lane is not None:
                        self.call_lane = lane
                    self.command('answer')
                else:
                    raise RuntimeError('no incoming call to answer')
            elif method == 'Hangup':
                self.hangup_call(path, method=method)
            elif method == 'A22xSetHeld':
                if self.is_ims_call(path):
                    return self.multi_set_held(path, args[0])
                if (type(args[0]) is not bool or state not in (self.ACTIVE, self.HELD)
                        or not self.call_value(path, 'A22xCanHold')):
                    raise RuntimeError('hold is not available on this call')
                if bool(args[0]) != (state == self.HELD):
                    self.manage(4)
            elif method == 'SendDtmf':
                self.send_dtmf(path, args[0])
            else:
                raise RuntimeError('not supported yet')
            return None
        if self.persim is not None:
            result = self.persim.voice_modem(path, method, args)
            if result is not self.persim.BASE:
                return result
        if method in ('HoldAndAccept', 'HangupAndAccept') and self.multi_paths:
            target = self.multi_target(self.WAITING, self.HELD)
            if not target:
                raise RuntimeError('no additional IMS call')
            self.multi_control('accept' if method == 'HoldAndAccept' else 'replace', target)
            return None
        if method == 'ListCalls':
            return V('(ao)', (list(self.calls),))
        if method == 'CreateCall':
            number = call_destination(args[0])
            if self.call_current() or self.ims_owns_voice():
                raise RuntimeError('there is a call already')
            path = self.call_add(2, number)
            self.announce(path)
            return V('(o)', (path,))
        if method == 'DeleteCall':
            target = args[0]
            if target in self.calls:
                self.hangup_call(target, method=method)
                if not self.multi_key(target) and self.call_value(target) != self.TERMINATED:
                    # DeleteCall must not tear down the D-Bus object on an unconfirmed release.
                    return None
                if getattr(self, 'ringing', None) == target:
                    self.ringing = None
                self.announced.discard(target)
                del self.calls[target]
                if self.multi_key(target):
                    self.multi_sync()
                if self.persim is not None:
                    self.persim.publish_calls()
                    self.persim.call_signal(target, 'CallDeleted')
                else:
                    self.update(MODEM, iface, Calls=V('ao', list(self.calls)))
                    self.emit(MODEM, iface, 'CallDeleted', V('(o)', (target,)))
                self.remove(target)
                self.audio()
            return None
        if method == 'HangupAll' and (self.multi_paths or self.multi_draining):
            if self.multi_paths and not self.multi_draining:
                if not self.ims_send('multi drop-all'):
                    raise RuntimeError('IMS controller unavailable')
                self.multi_closing.update(self.multi_paths)
                self.multi_draining = True
                self.multi_tones_off(self.multi_target(self.ACTIVE))
                self.multi_publish()
            return None
        if method == 'HangupAll':
            if self.cs_closing:
                # A duplicate request must not bypass the pending survivor check.
                return None
            active = [p for p in list(self.calls) if PROPS[p][I + '.Call']['State'].unpack() != self.TERMINATED]
            if len(active) > 1:
                live = self.call_live()
                if active != live or len(live) != 2 or any(self.calls[p] is None for p in live):
                    raise RuntimeError('unconfirmed ordinary call identifiers')
                target = next((p for p in live if self.call_value(p) != self.ACTIVE), None)
                if not target:
                    raise RuntimeError('unconfirmed ordinary call states')
                self.hangup_call(target, method=method)
                self.cs_closing = {p: self.calls[p] for p in live}
            elif active:
                for p in active:
                    self.hangup_call(p, method=method)
            return None
        if method == 'HoldAndAccept':
            self.manage(4)
            return None
        if method == 'HangupAndAccept':
            self.manage(2)
            return None
        if method == 'CallWaitingQuery':
            raise RuntimeError('network call waiting setting is unknown')
        raise RuntimeError('not supported yet')

    # -- persistent IMS: one service owns one registration and the active media path
    def ims_lane(self):
        # 1C: one IMS registration, on the SIM chosen for calls (voice-sim 2 -> SIM2).
        try:
            return 1 if self.sim2 is not None and _read_text(VOICE_SIM_FILE).strip() == '2' else 0
        except OSError:
            return 0

    def sim2_sample(self):
        try:
            return slot2_sample_now()
        except OSError:
            return None

    def ims_enabled(self):
        try:
            if Path(VOLTE_SWITCH).read_text().strip() != 'on' or os.path.exists(RADIO_OFF):
                return False
        except OSError:
            return False
        if self.ims_lane():
            ev = self.sim2_sample()
            return ev is not None and ev.sample.status == 'READY'
        return getattr(self, 'sim_prev', None) == 'READY'

    def ims_back_off(self):
        self.ims_retry_at = time.monotonic() + self.ims_backoff
        self.ims_backoff = min(600, 2 * self.ims_backoff)

    def _ims_reaped(self):
        # Called only where the existing poll/wait path releases this owner.
        proc, self.ims_proc = self.ims_proc, None
        pid, rc = getattr(proc, 'pid', None), getattr(proc, 'returncode', None)
        if type(pid) is not int or type(rc) is not int or not (1 < pid < 2**22 and -64 <= rc <= 255):
            return
        try:
            # One best-effort write to inherited local stdout. No retry or fd flag changes.
            if stat.S_ISSOCK(os.fstat(1).st_mode):
                with socket.fromfd(1, socket.AF_UNIX, socket.SOCK_STREAM) as out:
                    if out.getsockopt(socket.SOL_SOCKET, socket.SO_DOMAIN) == socket.AF_UNIX:
                        out.send(f'IMS reaped v1 {pid} {rc}\n'.encode('ascii'), socket.MSG_DONTWAIT | socket.MSG_NOSIGNAL)
        except OSError:
            pass

    def ims_poll(self):
        if self.ims_proc is not None and self.ims_proc.stdout.closed:
            # stdout closed before the child finished exiting. Keep its ownership until it is reaped.
            if self.ims_proc.poll() is not None:
                self._ims_reaped()
        if not self.ims_enabled() or (self.ims_proc is not None and getattr(self, 'ims_proc_lane', 0) != self.ims_lane()):
            self.ims_stop()
            return
        if self.ims_lane():
            try:
                self.ims2_iface()
            except (OSError, RuntimeError, ValueError) as e:
                print('SIM2 IMS session:', type(e).__name__, flush=True)
        if self.ims_proc is not None or (self.volte and self.volte.poll() is None):
            return
        if self.volte_up is not None or self.volte_retry_at:
            return  # Wait for the interface helper before starting a new owner.
        if time.monotonic() < self.ims_retry_at:
            return
        try:
            lane = self.ims_lane()
            if lane and not self.ims2_ready():
                return
            proc = subprocess.Popen([sys.executable, IMS2_DIR + '/a22x_ims.py' if lane else IMS_SERVICE],
                                    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
                                    bufsize=1, env=dict(os.environ, A22X_IMS_LANE='1') if lane else None)
        except OSError as e:
            self.ims_back_off()
            print('could not start IMS service:', type(e).__name__, flush=True)
            return
        self.ims_proc, self.ims_started = proc, time.monotonic()
        self.ims_proc_lane = lane
        print('IMS service started for SIM%d' % (lane + 1), flush=True)
        self.ims_stop_at = None
        self.ims_registered = self.ims_stopping = self.ims_pending_end = False
        self.ims_buffer.clear()
        self.multi_bind(proc)
        os.set_blocking(proc.stdout.fileno(), False)
        GLib.io_add_watch(proc.stdout, GLib.PRIORITY_DEFAULT, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR,
                          self.ims_line, proc)

    def ims2_ready(self):
        # a22x2 has the module's alias (link-local + P-CSCF) and a global address from the network.
        try:
            words = _read_text('/sys/class/net/a22x2/ifalias').split()
            addrs = _read_text('/proc/net/if_inet6').splitlines()
        except OSError:
            return False
        return len(words) == 3 and any(l.split()[5:6] == ['a22x2'] and l.split()[3] == '00' for l in addrs if len(l.split()) >= 6)

    def ims2_iface(self):
        # SIM2's IMS session (stock frames for the second SIM's IMS PDN: DEFINE CID 6 'IMS' [126]=3, ACTIVATE act 3)
        # once per SIM2 LTE generation; then ims-up.sh a22x2 for its address and the P-CSCF routes.
        ev = self.sim2_sample()
        if ev is None or ev.sample.status != 'READY' or ev.sample.ps_act != 33 or ev.sample.ps not in (2, 6):
            return
        up = getattr(self, 'ims2_up', None)
        if up is not None:
            if up.poll() is None:
                return
            self.ims2_up = None
        if self.ims2_ready():
            return
        now = time.monotonic()
        key = (ev.run_ns, ev.sample.epoch, ev.card_event)
        if os.path.exists('/sys/class/net/a22x2/ifalias') and len(_read_text('/sys/class/net/a22x2/ifalias').split()) == 3:
            if now - getattr(self, 'ims2_up_at', -1e9) >= 20:
                self.ims2_up_at = now
                self.ims2_up = subprocess.Popen(['sh', IMS2_DIR + '/ims-up.sh', 'a22x2'], stdin=subprocess.DEVNULL,
                                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            return
        last = getattr(self, 'ims2_pdn', None)
        # Same card and still no IMS bearer: back off 60 s, 120 s, ... up to 15 min (a network that refuses IMS,
        # e.g. in roaming, otherwise gets a request every minute that also occupies the command queue).
        if last is not None and last[0] == key and now - last[1] < min(900, 60 * 2 ** last[2]):
            return
        tries = last[2] + 1 if last is not None and last[0] == key else 0
        define = bytearray(142)
        define[0], define[1], define[2], define[3:6], define[126] = 1, IMS2_CID, 6, b'IMS', 3
        activate = bytearray(241)
        activate[0], activate[1] = 3, IMS2_CID
        self.ims2_pdn = (key, now, tries)
        self.command('raw1 0d0103' + define.hex())
        self.command('raw1 0d0403' + activate.hex())
        print('SIM2 IMS session requested', flush=True)

    def ims_send(self, command):
        proc = self.ims_proc
        if proc is None or proc.poll() is not None or self.ims_stopping:
            return False
        try:
            proc.stdin.write(command + '\n')
            proc.stdin.flush()
        except (OSError, ValueError):
            if command.startswith('call '):
                raise  # A failed handoff does not establish that the worker saw no call.
            return False
        return True

    def ims_stop(self):
        self.ussi_reset()
        if self.ims_proc is None or self.ims_stopping:
            return
        self.ims_send('quit')
        self.ims_stop_at = time.monotonic()
        self.ims_stopping, self.ims_registered = True, False
        # EOF also asks the service to deregister, including when it was busy with the network.
        try:
            self.ims_proc.stdin.close()
        except OSError:
            pass
        # A child stuck in modem or network I/O must not own the next SIM indefinitely.
        # Let GLib continue delivering other modem events while this child winds down.
        GLib.timeout_add_seconds(IMS_QUIT_GRACE, self.ims_stop_timeout, self.ims_proc, False)

    def ims_stop_timeout(self, proc, final):
        if proc is self.ims_proc and self.ims_stopping and proc.poll() is None:
            if final:
                proc.kill()
            else:
                proc.terminate()
                GLib.timeout_add_seconds(IMS_TERM_GRACE, self.ims_stop_timeout, proc, True)
        return False

    def ims_shutdown(self):
        proc = self.ims_proc
        if proc is not None:
            self.ims_stop()
            try:
                proc.wait(timeout=IMS_QUIT_GRACE)
            except subprocess.TimeoutExpired:
                self._stop_proc(proc, timeout=IMS_TERM_GRACE)
            proc.stdout.close()
            self._ims_reaped()

    def ims_line(self, source, condition, proc):
        if proc is not self.ims_proc:
            return False
        # A buffered readline() may consume several events on the first IO_IN and then strand the rest.
        # Read nonblocking bytes and retain incomplete lines across GLib dispatches.
        while True:
            try:
                chunk = os.read(proc.stdout.fileno(), 4096)
            except BlockingIOError:
                return True
            except OSError:
                chunk = b''
            if not chunk:
                self.ims_eof(proc)
                return False
            self.ims_buffer.extend(chunk)
            while b'\n' in self.ims_buffer:
                line, _, self.ims_buffer = self.ims_buffer.partition(b'\n')
                self.ims_event(line.decode('ascii', errors='replace').strip())
            if len(self.ims_buffer) > 4096:
                self.ims_stop()
                self.ims_buffer.clear()

    def ims_eof(self, proc):
        if proc is not self.ims_proc:
            return
        self.multi_finish()
        self.multi_bind(None)
        planned = self.ims_stopping
        self.ims_stop()
        proc.stdout.close()
        if proc.poll() is not None:
            self._ims_reaped()
        self.ims_pending_end = False
        if planned:
            self.ims_retry_at, self.ims_backoff = 0.0, 30
        else:
            if time.monotonic() - getattr(self, 'ims_started', time.monotonic()) > 600:
                self.ims_backoff = 30
            self.ims_back_off()
        path, self.volte_path = self.volte_path, None
        if path in self.calls:
            state = PROPS[path][I + '.Call']['State'].unpack()
            # EOF cannot tell whether the worker already sent INVITE.
            if state != self.TERMINATED:
                self.call_state(path, self.TERMINATED, 6)

    def ims_event(self, line):
        word, _, detail = line.partition(' ')
        if word == 'ussi':
            self.ussi_event(detail)
            return
        if word == 'multi':
            self.multi_observe(detail)
            self.multi_publish()
            return
        if (self.multi_paths or self.multi_draining) and word not in ('registered', 'unregistered'):
            return
        if word == 'out':
            key, _, event = detail.partition(' ')
            if key != self.ims_dial_key:
                return
            word, _, detail = event.partition(' ')
            if word not in ('progress', 'ringing', 'active', 'ended', 'fallback'):
                return
            if word == 'active':
                self.ims_dial_active = True  # Hangup can cross the handoff to multi.
            if word in ('ended', 'fallback'):
                self.ims_dial_key = None
                if self.ims_pending_end:
                    self.ims_pending_end = False
                    return
        elif word == 'fallback' or (self.ims_dial_key and word in ('progress', 'ringing', 'active', 'ended')):
            # An incoming dialog can finish before it was ever announced.
            return
        if word in ('registered', 'unregistered'):
            self.ussi_reset()
            self.ims_registered = word == 'registered' and not self.ims_stopping
            self.multi_publish()
            return
        if word == 'incoming':
            if self.ims_stopping:
                return
            if self.call_current() or self.ims_pending_end or not self.present:
                self.ims_send('busy')
                if not self.ims_dial_key:
                    self.ims_pending_end = True
                return
            number = detail if re.fullmatch(r'\+?[0-9]{1,32}', detail) else ''
            self.call_lane = getattr(self, 'ims_proc_lane', 0)
            path = self.call_add(1, number)
            self.volte_path = self.ringing = path
            self.volte_can_fallback = False
            self.call_state(path, self.RINGING_IN, 2)
            self.announce(path)
            return
        if self.ims_pending_end and detail != 'incoming-collision':
            if word in ('ended', 'fallback'):
                self.ims_pending_end = False
            return
        path = self.volte_path
        if path not in self.calls:
            return
        state = PROPS[path][I + '.Call']['State'].unpack()
        if state == self.TERMINATED:
            return
        if word in ('progress', 'ringing', 'active'):
            self.volte_can_fallback = False
        if word == 'ringing' and state == 1:
            self.call_state(path, self.RINGING_OUT, 1)
        elif word == 'active':
            self.call_state(path, self.ACTIVE, 3)
        elif word == 'ended':
            self.volte_path = None
            self.call_state(path, self.TERMINATED, 5 if detail in ('busy', 'declined') else
                            6 if detail.startswith('failed') else 4)
            if state == self.RINGING_IN:
                cause = detail if detail in ('remote', 'declined', 'busy', 'unanswered', 'unavailable') else 'other'
                print('MT end IMS applied', cause, 'mono_ms', time.monotonic_ns() // 1000000, flush=True)
        elif word == 'fallback':
            self.volte_path = None
            before_invite = detail in ('not-registered', 'not-a-full-number', 'incoming-collision')
            if state == 1 and before_invite and self.volte_can_fallback and not self.ims_stopping:
                self.volte_fallback(path)
            else:
                self.call_state(path, self.TERMINATED, 6)

    def volte_start(self, path):
        if not self.ims_registered or self.ims_pending_end or not self.ims_enabled():
            return False
        if getattr(self, 'ims_proc_lane', 0):
            ev = self.sim2_sample()
            if ev is None or ev.sample.ps_act != 33:
                return False
            self.call_lane = 1
        else:
            try:
                act = next((w[4:] for w in Path(STATE).read_text().split() if w.startswith('act=')), '')
                if int(act, 0) != 33:
                    return False
            except (OSError, ValueError):
                return False
        number = PROPS[path][I + '.Call']['Number'].unpack()
        self.ims_dial_serial += 1
        self.ims_dial_key = str(self.ims_dial_serial)
        self.ims_dial_active = False
        number = '@' + self.ims_dial_key + ' ' + number
        try:
            if not self.ims_send('call ' + number):
                self.ims_dial_key = None
                return False
        except (OSError, ValueError):
            # Keep ownership until the worker finishes. A late fallback must not start a second call.
            self.volte_path, self.volte_can_fallback = path, False
            self.ims_stop()
            return True
        self.volte_path, self.volte_can_fallback = path, True
        print('call over VoLTE', flush=True)
        return True

    def volte_hangup(self):
        # The service emits the old dialog's terminal event after processing hangup. Do not bind a new
        # VoLTE call until that event has arrived. Ordinary calls can proceed in the meantime.
        if not self.ims_send('hangup'):
            return False
        self.ims_pending_end = True
        return True

    def volte_fallback(self, path):
        # The worker may reply after the SIM, radio or modem was removed.
        if not self.present or not self.ims_enabled():
            self.call_state(path, self.TERMINATED, 6)
            return
        print('VoLTE unavailable, dialling over CS', flush=True)
        self.audio()
        try:
            if self.persim is not None:
                self.persim.fallback_dial(path)     # D18: CS on the call's own SIM
                return
            self.command('dial ' + PROPS[path][I + '.Call']['Number'].unpack())
        except (OSError, RuntimeError):
            self.call_state(path, self.TERMINATED, 6)

    def volte_address(self):
        """Does the IMS interface have a global address?"""
        try:
            return any(l.split()[3] == '00' and l.split()[5] == 'a22x1' for l in _read_text('/proc/net/if_inet6').splitlines())
        except (OSError, IndexError):
            return False

    def volte_iface_failed(self):
        self.volte_retry_at = time.monotonic() + self.volte_retry_delay
        self.volte_retry_delay = min(300, self.volte_retry_delay * 2)
        print('IMS interface setup failed, retry scheduled', flush=True)

    def volte_iface(self):
        """Retry failed setup on the same alias without discarding its global address."""
        if self.volte_up is not None:
            result = self.volte_up.poll()
            if result is None:
                return
            self.volte_up = None
            if result:
                self.volte_iface_failed()
            else:
                self.volte_retry_at, self.volte_retry_delay = 0.0, 5
        try:
            if _read_text(VOLTE_SWITCH).strip() != 'on':
                return
            alias = tuple(_read_text(VOLTE_ALIAS).split())
        except OSError:
            self.volte_alias = None
            return
        if len(alias) != 3:
            return
        if alias == self.volte_alias and (not self.volte_retry_at or time.monotonic() < self.volte_retry_at):
            return
        if self.ims_owns_voice() or self.ims_pending_end or self.call_current():
            return
        if alias != self.volte_alias:
            # A change in the proxy slots alone must not remove our registered address.
            if self.volte_alias is not None and alias[0] != self.volte_alias[0]:
                subprocess.run(['ip', '-6', 'addr', 'flush', 'dev', 'a22x1', 'scope', 'global'], timeout=5)
            self.volte_alias = alias
            self.volte_retry_at, self.volte_retry_delay = 0.0, 5
        try:
            self.volte_up = subprocess.Popen(['/bin/sh', VOLTE_UP], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
        except OSError:
            self.volte_iface_failed()

    def volte_cleanup(self):
        """A registration that a broken call (or a reboot in a call) has left would draw calls to the phone into IMS,
        where nothing answers them: take it off. Each failed attempt waits twice as long before the next (1 to 30 min);
        once the registration has run out in the network by itself, the mark is just removed."""
        # A persistent IMS installation owns its journal between child processes too.
        if self.ims_proc is not None or os.path.isfile(IMS_SERVICE):
            return
        if not os.path.exists(VOLTE_MARK):
            self.volte_clean_tries = 0
            return
        if (self.volte and self.volte.poll() is None) or not self.volte_address():
            return
        try:
            age = time.time() - os.stat(VOLTE_MARK).st_mtime
        except OSError:
            return
        if age > VOLTE_REG_LIFE:
            try:
                os.unlink(VOLTE_MARK)
            except OSError:
                pass
            self.volte_clean_tries = 0
            print('the left-over IMS registration has run out by itself', flush=True)
            return
        wait = min(VOLTE_CLEAN_FIRST * 2 ** self.volte_clean_tries, VOLTE_CLEAN_MAX)
        if time.monotonic() - self.volte_clean_at < wait:
            return
        self.volte_clean_at = time.monotonic()
        self.volte_clean_tries += 1
        self.volte = subprocess.Popen([sys.executable, VOLTE_CALL, '--deregister'], stdin=subprocess.DEVNULL,
                                      stdout=subprocess.DEVNULL)
        print('taking a left-over IMS registration off (attempt %d)' % self.volte_clean_tries, flush=True)

    # -- USSD
    # -- cell broadcast (D11)
    def _cb_context(self):
        if (not self.owns_bus_name or not self.imsi_received or getattr(self, 'sim_prev', None) != 'READY'
                or os.path.exists(RADIO_OFF)):
            return None
        try:
            return cb_context(self.home, _read_text(SIM_STATUS), _read_text(STATE), _read_text(REPORTS))
        except (OSError, UnicodeError):
            return None

    def _cb_offer(self):
        raw = _cb_document()
        if raw is None:
            self._cb_after = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
            return None
        context = self._cb_context()
        now = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        offer = cb_select(raw, context, os.environ.get('INVOCATION_ID'), now)
        if offer is None:
            # Do not let a stale grant become eligible when the network returns.
            self._cb_after = now
            return None
        if offer.issued_ns > getattr(self, '_cb_after', 0):
            return offer
        return None

    def cb_setup(self):
        """Only change broadcast ranges for a current slot-1 policy."""
        if (CB_PROFILE_MODE != 'local-v1' or self.cb_pending is not None or
                getattr(self, '_cb_outstanding', None) is not None):
            return
        offer = self._cb_offer()
        if offer is None:
            return
        ranges = offer.ranges
        # Repeated READY, a new serving PLMN or a change of roaming alone
        # need no identical rewrite. Actual removal clears cb_done.
        key = (offer.context.first_ms, offer.context.home, ranges)
        if getattr(self, 'cb_done', False) and getattr(self, '_cb_last', None) == key:
            self._cb_after = offer.issued_ns
            return
        data = bytes([1, len(ranges), 0]) + b''.join(a.to_bytes(2, 'little') + b.to_bytes(2, 'little') for a, b in ranges)
        try:
            # The first poll may run after a fast 041a verdict. Keep a cursor independent
            # of sec_seen(), which also advances when a USSD request is submitted.
            try:
                floor = self.cb_head()
                if floor is None:
                    floor = self._sec_head()
            except (OSError, ValueError, IndexError):
                floor = None
            if self.cb_seq is None:
                self.cb_seq = floor
            # A changed document, lost scope or missing cursor permits no new write.
            if floor is None or self._cb_offer() != offer:
                return
            # Consume the approval before the existing command. Unknown outcome
            # (including an exception or a timeout) cannot trigger a retry.
            self._cb_after = offer.issued_ns
            self._cb_last = key
            self._cb_outstanding = offer.context
            started_ns = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
            self.command('raw 041a03' + data.hex())
            self.cb_done = True
            print('cell broadcast channels requested:', ', '.join('%d-%d' % r for r in ranges), flush=True)
            # Keep the original deadline, but use the end of our flushed log as
            # the lower bound. An earlier or same-tick answer is ambiguous.
            self.cb_pending = (floor, time.monotonic_ns() // 1_000_000, started_ns)
            self._radio_deadline()
        except (OSError, RuntimeError) as e:
            print('cell broadcast:', type(e).__name__, flush=True)

    def cb_head(self):
        """Prefer the dedicated slot interface when present. Never mix sequence spaces."""
        try:
            head = _read_text(CB_HEADS)
        except FileNotFoundError:
            if self.cb_dedicated:
                raise
            return None
        if not self.cb_dedicated:
            self.cb_dedicated = True
            self.cb_pending, self.cb_seq = None, None
            self.cb_pages.clear()
        fields = head.split()
        if (not head.endswith('\n') or len(fields) != 3 or fields[0] != 'v1' or
                not all(s.isascii() and s.isdigit() and len(s) <= 20 and int(s) < 1 << 64 for s in fields[1:])):
            raise ValueError('invalid broadcast counters')
        return int(fields[1])

    def cb_read(self):
        """Read SIM1 pages only when they change. SIM2 has a separate, passive queue."""
        try:
            high = self.cb_head()
            if high is None:
                return False
            if (self.cb_seq is None or high < self.cb_seq or
                    self.cb_pending is not None and high < self.cb_pending[0]):
                self.cb_seq, self.cb_pending = high, None
                self.cb_pages.clear()
                return True
            if high == self.cb_seq:
                self.cb_poll([])
                return True
            text = _read_text(CB_ROWS)
            if not text.endswith('\n'):
                raise ValueError('incomplete broadcast snapshot')
            rows = [r.split() for r in text.splitlines()]
            # A complete read can include later events than the separate head read.
            if not rows or len(rows) > 32:
                raise ValueError('invalid broadcast row count')
            for r in rows:
                if (len(r) not in (4, 5) or r[2] != 'ipc0' or r[3] not in ('040d/3', '041a/3', '8001/2')
                        or not (r[0].isascii() and r[0].isdigit() and len(r[0]) <= 20 and 0 < int(r[0]) < 1 << 64)
                        or not (r[1].isascii() and r[1].isdigit() and len(r[1]) <= 10 and int(r[1]) < 1 << 32)
                        or (len(r) == 5 and (len(r[4]) > 180 or any(c not in '0123456789abcdef' for c in r[4])))):
                    raise ValueError('invalid broadcast row')
                size = len(r[4]) if len(r) == 5 else 0
                if size not in {'040d/3': (0, 180), '041a/3': (2,), '8001/2': (10,)}[r[3]]:
                    raise ValueError('incomplete broadcast row')
            last = int(rows[-1][0])
            if (last < high or len(rows) != min(32, last) or
                    any(int(r[0]) != last - len(rows) + i for i, r in enumerate(rows, 1))):
                raise ValueError('inconsistent broadcast sequence')
            if self.cb_pending is not None and last != high:
                # A complete newer snapshot is still useful for pages.
                self.cb_pending = None
                print('cell broadcast verdict unavailable after head change', flush=True)
        except (OSError, ValueError):
            self._radio_fault()
            # Retry a racing snapshot on the next poll. The verdict still expires.
            if self.cb_seq is not None:
                self.cb_poll([])
            return True
        self.cb_poll(rows)
        return True

    def cb_poll(self, rows):
        """Consume only SIM1 broadcast events. A command write alone confirms no modem verdict."""
        if self.cb_seq is None:
            self.cb_seq = max((int(r[0]) for r in rows if r and r[0].isdigit()), default=0)
            return
        if self.cb_pending is not None:
            elapsed_ns = time.clock_gettime_ns(time.CLOCK_BOOTTIME) - self.cb_pending[2]
            if not 0 <= elapsed_ns <= 5_000_000_000:
                self.cb_pending = None
                print('cell broadcast verdict unavailable after deadline', flush=True)
        # Freeze the upper time bound before handling any deferred pages.
        seen_ms = time.monotonic_ns() // 1_000_000 if self.cb_pending is not None else None
        code = None
        for r in rows:
            if len(r) < 4 or not r[0].isdigit() or int(r[0]) <= self.cb_seq:
                continue
            seq = int(r[0])
            if seq > self.cb_seq + 1:
                self.cb_pages.clear()
                if self.cb_dedicated:
                    print('cell broadcast ring gap, missing %d events' % (seq - self.cb_seq - 1), flush=True)
            if self.cb_pending is not None and seq > max(self.cb_seq, self.cb_pending[0]) + 1:
                self.cb_pending = None
                print('cell broadcast verdict unavailable after ring gap', flush=True)
            self.cb_seq = seq
            if r[2] != 'ipc0' or r[3] not in ('040d/3', '8001/2'):
                continue
            try:
                data = bytes.fromhex(r[4]) if len(r) == 5 else b''
            except ValueError:
                data = b''
            if r[3] == '040d/3':
                self.cb_page(data)
                continue
            if not self.cb_dedicated or self.cb_pending is None or seq <= self.cb_pending[0]:
                continue
            # A verdict is provisional until the entire new IPC0 suffix is
            # consumed. Do not lose later pages on ambiguity, even on refusal.
            if code is not None or len(data) != 5 or data[:3] != b'\x04\x1a\x03' or not r[1].isdigit():
                self.cb_pending = None
                print('cell broadcast verdict unavailable after ambiguous response', flush=True)
                continue
            logged_ms = self.cb_pending[1]
            ms = int(r[1])
            delta_ms = (ms - logged_ms) & 0xffffffff
            if ms > 0xffffffff or not 0 < delta_ms <= min(5000, seen_ms - logged_ms):
                self.cb_pending = None
                print('cell broadcast verdict unavailable after uncertain timing', flush=True)
                continue
            code = data[3] | data[4] << 8
        if code is None or self.cb_pending is None:
            return
        started_ns = self.cb_pending[2]
        self.cb_pending = None
        if getattr(self, '_cb_outstanding', None) is None or self._cb_context() != self._cb_outstanding:
            print('cell broadcast verdict unavailable after context change', flush=True)
            return
        # Page handling and the context check may themselves cross the deadline.
        now_ns = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
        if not 0 <= now_ns - started_ns <= 5_000_000_000:
            print('cell broadcast verdict unavailable after deadline', flush=True)
            return
        self._cb_after = now_ns
        self._cb_outstanding = None
        print('cell broadcast channels %s by the modem (%04x)' % ('accepted' if code == 0x8000 else 'refused', code),
              flush=True)

    def cb_page(self, data):
        p = cb_page_parse(data)
        if not p:
            self.cb_pages.clear()
            return
        serial, mid, n, total, text = p
        now = time.clock_gettime(time.CLOCK_BOOTTIME)
        for key, stamp in list(self.cb_seen.items()):
            if not 0 <= now - stamp < 24 * 3600:
                del self.cb_seen[key]
        for key, (stamp, _, _) in list(self.cb_pages.items()):
            if not 0 <= now - stamp < 300:
                del self.cb_pages[key]
        key = (serial, mid)
        if key in self.cb_seen:
            return
        meta = (data[0], data[6], total)  # IPC kind, DCS, declared page count
        if key not in self.cb_pages:
            if len(self.cb_pages) >= 32:
                del self.cb_pages[next(iter(self.cb_pages))]
            self.cb_pages[key] = (now, meta, {})
        _, previous, pages = self.cb_pages[key]
        if previous != meta or (n in pages and pages[n][0] != data[:90]):
            # Do not let a conflicting duplicate silently rewrite a pending page.
            del self.cb_pages[key]
            return
        pages[n] = (data[:90], text)
        if len(pages) != total:
            return
        del self.cb_pages[key]
        if len(self.cb_seen) >= 256:
            del self.cb_seen[next(iter(self.cb_seen))]
        self.cb_seen[key] = now
        body = ''.join(pages[k][1] for k in range(1, total + 1)).replace('\x00', '\ufffd')
        print('cell broadcast on channel %d: %d characters' % (mid, len(body)), flush=True)
        try:
            with open(CB_LOG, 'a') as f:
                f.write('%s channel %d serial %04x\n%s\n' % (time.strftime('%F %T'), mid, serial, body))
        except OSError:
            pass
        self.notify_user('Екстрене сповіщення' + (' (тест)' if mid in (4380, 4393, 4398, 4399) else ''), body)

    @staticmethod
    def notify_user(title, text):
        """Queue an urgent notification without blocking the modem's D-Bus event loop."""
        if not NOTIFY_COMMAND:
            print('notification helper unavailable', flush=True)
            return
        try:
            subprocess.Popen([*NOTIFY_COMMAND, 'cell-broadcast', title, text],
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except (OSError, ValueError) as e:
            print('notification:', type(e).__name__, flush=True)

    # USSI uses the same Modem3gpp.Ussd methods and the existing IMS child.
    # A negative modem verdict enables *a future explicit request* only.
    @staticmethod
    def ussi_now():
        return time.clock_gettime_ns(time.CLOCK_BOOTTIME) // 1_000_000

    @staticmethod
    def ussi_modem_clock():
        # q1_scan timestamps SEC events with ktime_get_ns() in u32 ms.
        return (time.monotonic_ns() // 1_000_000) & 0xffffffff

    def ussi_reset(self):
        if self.ussi_id:
            self.ussi_end(error='IMS registration ended')
        self.ussi_cookie, self.ussi_mode = None, None
        self.ussi_probe, self.ussi_selected = None, False
        if getattr(self, 'sim_prev', 'READY') != 'READY':
            # A local 0c08 reply has no SIM-generation or operation key.
            # Forget the old menu and bound late traffic to one response window.
            state = PROPS[MODEM][I + '.Modem.Modem3gpp.Ussd']['State'].unpack()
            if self.ussd_inv is not None or state == 3:
                self.ussd_hold = time.monotonic() + USSD_WAIT
            self.ussi_finish_probe('SIM changed')

    def ussi_available(self):
        if not (self.ussi_cookie and self.ims_registered and self.present and self.ims_enabled()
                and not self.ims_stopping and not self.ims_pending_end and self.ims_proc is not None
                and self.ims_proc.poll() is None and not self.call_current()):
            return False
        if self.ussi_mode != 'exempt' and (not self.connected() or os.path.exists(SWITCH)):
            return False
        if self.persim is not None and getattr(self, 'ims_proc_lane', 0) != 0:
            return False        # D18: USSI belongs to SIM1's IMS registration only
        try:
            act = next((w[4:] for w in _read_text(STATE).split() if w.startswith('act=')), '')
            return int(act, 0) == 33
        except (OSError, ValueError):
            return False

    def ussi_finish_probe(self, reason):
        self.ussi_probe = None
        self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 1),
                    NetworkRequest=V('s', ''), NetworkNotification=V('s', ''))
        self.ussd_done(error=reason)

    def ussi_evidence(self, port, kind, data, seq, stamp):
        probe = self.ussi_probe
        if probe is None or port != 'ipc0' or not self.ussd_inv:
            return False
        if seq != probe['next']:
            self.ussi_probe = None
            return False
        probe['next'] += 1
        if kind == '8001/2' and data[:3] == b'\x0c\x08\x01' and len(data) >= 5:
            if data[3:5] != b'\x24\x81':
                self.ussi_probe = None
                return False
            proof = 'refused'
        elif kind == '0c08/3' and len(data) >= 3:
            if data[0] != 5 or data[2] != 0:
                self.ussi_probe = None
                return False
            proof = 'unsupported'
        else:
            return False
        now = self.ussi_now()
        # A slow poll may collect a whole ring in one read. Compare the
        # individual event stamps too, taking account of the u32 rollover.
        valid = re.fullmatch('[0-9]{1,10}', stamp) and int(stamp) <= 0xffffffff
        delta = (int(stamp) - probe['mono']) & 0xffffffff if valid else 0xffffffff
        millis = (self.ussi_modem_clock() - probe['mono']) & 0xffffffff
        if (proof in probe or now >= probe['end'] or now - probe['sent'] >= USSD_WAIT * 1000
                or delta > min(millis, USSD_WAIT * 1000)
                or ('first' in probe and not 0 <= delta - probe['first'] < 1500)):
            self.ussi_finish_probe('inconclusive modem refusal')
            return True
        probe[proof] = True
        if 'refused' in probe and 'unsupported' in probe:
            self.ussi_selected = self.ussi_available() and self.ussi_cookie == probe['generation']
            log_state = 'eligible' if self.ussi_selected else 'unavailable'
            print('USSD modem 8124 and status 5, future IMS request', log_state, flush=True)
            self.ussi_finish_probe('not supported by the modem (8124)')
        else:
            probe['first'] = delta
            probe['end'] = now + 1500
        return True

    def ussi_end(self, text=None, error=None):
        self.ussi_id = self.ussi_until = None
        self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 1),
                    NetworkRequest=V('s', ''), NetworkNotification=V('s', ''))
        self.ussd_done(text=text, error=error)

    def ussi_cancel(self, error):
        if self.ussi_id is not None and self.ussd_current():
            self.ims_send('ussi cancel %s %s' % (self.ussi_cookie, self.ussi_id))
            self.ussi_end(error=error)

    def ussi_tick(self):
        if not self.ussd_current():
            return
        now = self.ussi_now()
        if self.ussi_id is not None and now >= self.ussi_until:
            self.ussi_cancel('no answer from the network')
        if self.ussi_probe and now >= self.ussi_probe['end']:
            probe = self.ussi_probe
            reason = ('refused by the modem (8124)' if 'refused' in probe else
                      'not supported' if 'unsupported' in probe else 'no answer from the network')
            self.ussi_finish_probe(reason)

    def ussi_event(self, detail):
        words = detail.split(' ')
        if len(words) != 3:
            return
        token, state, payload = words
        if token == 'ready':
            if (self.ims_registered and not self.ims_stopping and self.ussi_cookie is None
                    and re.fullmatch('[0-9a-f]{16}', state) and payload in ('online', 'exempt')):
                self.ussi_cookie, self.ussi_mode = state, payload
            return
        if token != self.ussi_id or not self.ussd_current():
            return
        if self.ussi_now() >= self.ussi_until:
            self.ussi_cancel('response too late')
            return
        errors = {'busy': 'IMS busy', 'cancelled': 'cancelled', 'expired': 'no answer from the network',
                  'protocol': 'invalid network response', 'failed': 'IMS operation failed',
                  'unsupported': 'USSD over IMS not supported', 'lost': 'IMS registration ended',
                  'network1': 'network error', 'network2': 'unsupported language or alphabet',
                  'network3': 'unexpected data', 'network4': 'network busy'}
        if state not in ('need', 'result'):
            if state == 'unsupported':
                # 404 means this network does not support USSI. Do not retry
                # this command in CS. A future operation can use the modem.
                self.ussi_cookie, self.ussi_selected = None, False
            self.ussi_end(error=errors.get(state, 'IMS operation failed'))
            return
        try:
            if len(payload) > 2732:
                raise ValueError()
            text = '' if payload == '-' else base64.b64decode(payload, validate=True).decode('utf-8')
            if '\x00' in text or (state == 'need' and not text):
                raise ValueError()
        except ValueError:
            self.ussi_cancel('invalid IMS response')
            return
        if state == 'need':
            if self.ussd_inv is None:
                return
            self.ussi_until = self.ussi_now() + 120000
            self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 3),
                        NetworkRequest=V('s', text), NetworkNotification=V('s', ''))
            self.ussd_done(text)
        else:
            self.ussi_end(text=text)

    def ussi_request(self, method, value, inv):
        if not self.ussi_available():
            raise RuntimeError('USSD over IMS unavailable')
        if not 0 < len(value) <= 182 or re.search('[\x00-\x08\x0b-\x1f\x7f\ufffe\uffff]', value):
            raise ValueError('invalid USSD text')
        if method == 'Initiate':
            if not re.fullmatch(r'[*#][0-9*#]{1,180}#', value):
                raise ValueError('invalid USSD dial string')
            token = secrets.token_hex(8)
            action = 'start'
        else:
            token = self.ussi_id
            action = 'reply'
        payload = base64.b64encode(value.encode('utf-8')).decode('ascii')
        deadline = self.ussi_now() + USSD_WAIT * 1000
        if not self.ussd_current(before_write=True):
            return inv.return_dbus_error(I + '.Error.Core.WrongState', 'USSD owner changed')
        self.ussd_inv, self.ussd_at = inv, time.monotonic()
        self.ussi_id, self.ussi_until = token, deadline
        self._radio_deadline()
        self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 2),
                    NetworkRequest=V('s', ''), NetworkNotification=V('s', ''))
        if not self.ims_send('ussi %s %s %s %d %s' % (action, self.ussi_cookie, token, deadline, payload)):
            self.ussi_end(error='IMS control unavailable')

    def _ussd_path(self):
        # D18: the USSD state belongs to the modem of the session's SIM.
        return MODEM2 if self.persim is not None and self.ussd_lane == 1 else MODEM

    ussd_gen = None

    def ussd_current(self, before_write=False):
        """Invalidate a replaced card's dialogue locally. Do not send Cancel on its successor."""
        p = self.persim
        if p is None:
            return True
        path = self._ussd_path()
        if not (before_write or self.ussd_inv or self.ussi_id or self.ussi_probe or
                PROPS[path][p.USSD]['State'].unpack() in (2, 3)):
            self.ussd_gen = None
            return True
        if p.same(self.ussd_lane, self.ussd_gen, p.token(self.ussd_lane)):
            return True
        old, self.ussd_inv = self.ussd_inv, None
        self.ussd_gen = self.ussi_id = self.ussi_until = self.ussi_probe = None
        self.ussd_hold = time.monotonic() + USSD_WAIT
        self.update(path, p.USSD, State=V('u', 1), NetworkRequest=V('s', ''), NetworkNotification=V('s', ''))
        if old is not None:
            old.return_dbus_error(I + '.Error.Core.WrongState', 'USSD owner changed')
        return False

    def ussd_call(self, method, args, inv, path=MODEM):
        if not self.ussd_current():
            return inv.return_dbus_error(I + '.Error.Core.WrongState', 'USSD owner changed')
        self.ussi_tick()
        props = PROPS[path][I + '.Modem.Modem3gpp.Ussd']
        state = props['State'].unpack()
        lane = 1 if path == MODEM2 else 0
        if self.persim is not None and self.persim.ussd_busy(lane):
            # One USSD session at a time; the other SIM's session is never cancelled or answered from here.
            if method == 'Cancel' and state == 1:
                inv.return_value(None)
            else:
                inv.return_dbus_error(I + '.Error.Core.WrongState', 'USSD session active on the other SIM')
            return
        try:
            if method == 'Cancel':
                if self.ussi_id:
                    self.ussi_cancel('cancelled')
                    inv.return_value(None)
                    return
                if state == 1 and not self.ussd_inv:
                    inv.return_value(None)
                    return
                if not self.ussd_current(before_write=True):
                    return inv.return_dbus_error(I + '.Error.Core.WrongState', 'USSD owner changed')
                self.ussd_send(ussd_frame(3))
                self.ussd_done(error='cancelled')
                self.update(self._ussd_path(), I + '.Modem.Modem3gpp.Ussd', State=V('u', 1), NetworkRequest=V('s', ''))
                inv.return_value(None)
                return
            if ((self.persim.token(1) is None if self.persim is not None and lane else
                 getattr(self, 'sim_prev', 'READY') != 'READY') or
                    time.monotonic() < getattr(self, 'ussd_hold', 0)):
                inv.return_dbus_error(I + '.Error.Core.Failed', 'USSD waiting for a stable SIM')
                return
            if self.ussd_inv:
                inv.return_dbus_error(I + '.Error.Core.Failed', 'a USSD request is waiting for the network')
                return
            if method == 'Initiate' and state == 3:
                inv.return_dbus_error(I + '.Error.Core.Failed', 'the network waits for an answer: Respond or Cancel')
                return
            if method == 'Respond' and state != 3:
                inv.return_dbus_error(I + '.Error.Core.Failed', 'the network does not wait for an answer')
                return
            if method == 'Initiate' and not self.ussi_id:
                # USSD follows the SIM chosen for calls and SMS (voice-sim), like the stock dialer's default SIM.
                # D18: with per-SIM modems it follows the modem it was asked on.
                self.ussd_lane = lane if self.persim is not None else 1 if self.voice_sim2() else 0
                if self.persim is not None:
                    self.ussd_gen = self.persim.require(lane)
            if self.ussi_id or (method == 'Initiate' and self.ussi_selected and not self.ussd_lane):
                self.ussi_request(method, args[0], inv)
                return
            frame = ussd_frame(1 if method == 'Initiate' else 2, args[0])
        except PerSimRefused as e:
            return inv.return_dbus_error(I + '.Error.Core.' + e.error, str(e))
        except (ValueError, RuntimeError, OSError) as e:
            # Frame and transport errors may contain the original request.
            if isinstance(e, ValueError):
                reason = 'Invalid USSD text or dial string'
            elif isinstance(e, OSError):
                reason = 'USSD transport unavailable'
            else:
                reason = 'USSD request unavailable'
            inv.return_dbus_error(I + '.Error.Core.Failed', reason)
            return
        cursor = self.sec_seen()
        self.ussi_probe = None
        if not cursor:
            inv.return_dbus_error(I + '.Error.Core.Failed', 'USSD modem status unavailable')
            return
        self.ussd_hold = 0  # sec_seen() fenced off older indications
        if method == 'Initiate' and not self.ussd_lane and self.ussi_available():
            now = self.ussi_now()
            self.ussi_probe = dict(sent=now, end=now + USSD_WAIT * 1000, generation=self.ussi_cookie,
                                   next=self.sec_seq + 1, mono=self.ussi_modem_clock())
        if not self.ussd_current(before_write=True):
            return inv.return_dbus_error(I + '.Error.Core.WrongState', 'USSD owner changed')
        try:
            self.ussd_send(frame)
        except (OSError, RuntimeError):
            self.ussi_probe = None
            inv.return_dbus_error(I + '.Error.Core.Failed', 'The modem did not take the USSD command')
            return
        self.ussd_inv, self.ussd_at = inv, time.monotonic()
        self._radio_deadline()
        self.update(self._ussd_path(), I + '.Modem.Modem3gpp.Ussd', State=V('u', 2))
        print('USSD', 'request' if method == 'Initiate' else 'answer', 'sent', 'SIM%d' % (self.ussd_lane + 1), flush=True)

    ussd_lane = 0

    def ussd_send(self, frame):
        self.command(('raw1 ' if self.ussd_lane else 'raw ') + '0c0801' + frame.hex())

    def _sec_head(self):
        rows = _new_events(SEC, 0, boundary=True)
        head = rows[-1][0] if rows else 0
        # These readers share one sequence space only in legacy CB mode.
        if (head < (self.sec_seq or 0) or
                (not self.cb_dedicated and head < (self.cb_seq or 0)) or
                (self.cs_action and head < (self.cs_floor or 0))):
            raise OSError('SEC sequence went backwards')
        return head

    def sec_seen(self):
        """Remembers the last message in a22x_sms/sec, so that only newer ones are taken."""
        try:
            self.sec_seq = self._sec_head()
            return True
        except OSError:
            return False

    def ussd_done(self, text=None, error=None):
        self.ussi_probe = None
        inv, self.ussd_inv = self.ussd_inv, None
        if not inv:
            return
        if error:
            inv.return_dbus_error(I + '.Error.Core.Failed', 'USSD: ' + error)
        else:
            inv.return_value(V('(s)', (text,)))

    def ussd_timeout(self):
        """A missing SEC file cannot extend an outstanding D-Bus invocation."""
        if self.ussd_inv and not self.ussi_id and time.monotonic() - self.ussd_at > USSD_WAIT:
            self.update(self._ussd_path(), I + '.Modem.Modem3gpp.Ussd', State=V('u', 1))
            self.ussd_done(error='no answer from the network')

    def ussd_poll(self):
        """Read one SEC snapshot. Dedicated CB and CS verdicts can cross USSD activity."""
        self.ussi_tick()
        dedicated = self.cb_read()
        seen = self.sec_seq or 0
        floor = seen if dedicated else min(seen, self.cb_seq or 0)
        if self.cs_action and self.cs_floor is not None:
            floor = min(floor, self.cs_floor)
        try:
            rows = _new_events(SEC, floor)
        except OSError:
            self._radio_fault()
            self.ussd_timeout()
            return
        if not dedicated:
            self.cb_poll([r for _, r, _ in rows])
        # A new USSD submission can have advanced sec_seq while an ordinary
        # call command was in flight. Its 0C07 verdict has a separate cursor.
        if self.cs_action and self.cs_floor is not None:
            pending = self.cs_action
            for seq, r, data in rows:
                if self.cs_action is not pending:
                    break
                if seq > self.cs_floor:
                    self.cs_floor = seq
                    if (r[2:4] == ['ipc0', '8001/2'] and len(data) >= 5 and
                            data[:3] == b'\x0c\x07\x03'):
                        self.cs_verdict(data[3] | data[4] << 8)
        if self.sec_seq is None:
            self.sec_seq = rows[-1][0] if rows else 0
            self.ussd_timeout()
            return
        for seq, r, data in rows:
            if seq <= self.sec_seq:
                continue
            self.sec_seq = seq
            if r[2] != ('ipc1' if self.ussd_lane else 'ipc0'):
                continue
            if not self.ussd_lane and getattr(self, 'sim_prev', 'READY') != 'READY':
                continue
            if not self.ussd_current():
                continue
            hold = getattr(self, 'ussd_hold', 0)
            # A fresh unsolicited indication after expiry is still valid.
            if hold and (time.monotonic() < hold or
                         ((int(r[1]) - int(hold * 1000)) & 0xffffffff) >= 0x80000000):
                continue
            if self.ussi_id or self.ussi_evidence(r[2], r[3], data, seq, r[1]):
                continue
            if r[3] == '0c08/3' and len(data) >= 3:
                status, dcs, n = data[0], data[1], data[2]
                text = ussd_text(dcs, data[3:3 + n])
                need = status == 2
                ended = status >= 3
                self.update(self._ussd_path(), I + '.Modem.Modem3gpp.Ussd', State=V('u', 3 if need else 1),
                            **({'NetworkRequest': V('s', text)} if need else {'NetworkNotification': V('s', text)}))
                print('USSD from the network: status %d, %d characters' % (status, len(text)), flush=True)
                if ended and not text:
                    self.ussd_done(error={3: 'ended by the network', 4: 'answered elsewhere', 5: 'not supported',
                                          6: 'network timeout'}.get(status, 'status %d' % status))
                else:
                    self.ussd_done(text)
            elif r[3] == '8001/2' and len(data) >= 5 and data[0] == 0x0c and data[1] == 0x08:
                code = data[3] | data[4] << 8
                if code != 0x8000:
                    print('USSD refused by the modem: %04x' % code, flush=True)
                    self.update(self._ussd_path(), I + '.Modem.Modem3gpp.Ussd', State=V('u', 1))
                    self.ussd_done(error='refused by the modem (%04x)' % code)
        # Drain queued traffic even if the first poll came after a sleep.
        if getattr(self, 'ussd_hold', 0) and time.monotonic() >= self.ussd_hold:
            self.ussd_hold = 0
        self.ussd_timeout()

    def _radio_deadline(self):
        reader = getattr(self, 'radio_events', None)
        if reader is not None:
            reader.arm()

    def _radio_fault(self):
        reader = getattr(self, 'radio_events', None)
        if reader is not None:
            reader.fault = True

    def call_poll(self):
        try:
            self.ussd_poll()
        except Exception as e:              # never stop the call polling over a malformed USSD message
            self._radio_fault()
            print('USSD:', type(e).__name__, flush=True)
        try:
            rows = _new_events(CALLS, self.call_seq or 0, calls=True)
        except FileNotFoundError:
            self._radio_fault()
            self.call_seq = None  # disappeared, seed again for the next radio generation
            return True
        except OSError:
            self._radio_fault()
            # A transient read error must not discard the next incoming call.
            return True
        if self.call_seq is None:           # only what happens from now on
            self.call_seq = rows[-1][0] if rows else 0
            return True
        if not self.call_current():
            self.call_lane = 0
        for seq, _, b in rows:
            if seq > self.call_seq:
                self.call_seq = seq
                if getattr(self, 'call_lane', 0) == 1 and b[0] == 2:
                    continue            # DSDS: SIM1's call class while SIM2 has the call
                try:
                    self.modem_message(b[0] << 8 | b[1], b[2], b[3:])
                except Exception as e:
                    print('modem message failed:', type(e).__name__, flush=True)
        self.call1_poll()
        return True

    def sim2_service_ready(self):
        # 1C: the stock RIL's per-SIM start frames, which the module sends for SIM1 only (ap_script_data.h):
        # IPC_SMS_DEVICE_READY SET (0407/3, empty) and IPC_CALL_SET_CALL_BLOCK_STATUS 0 (0218/3 {0}), on SIM2's port,
        # once per SIM2 card generation after READY and registration.
        if self.sim2 is None or not self.present:
            return
        try:
            ev = slot2_sample_now()
        except OSError:
            return
        registered = (ev is not None and ev.sample.status == 'READY' and
                      (ev.sample.cs in (2, 6) or ev.sample.ps in (2, 6)))
        was = getattr(self, '_sim2_was_registered', False)
        self._sim2_was_registered = registered
        if not registered:
            return
        key = (ev.run_ns, ev.sample.epoch, ev.card_event)
        now = time.monotonic()
        # Once per card, and again on every new registration of it (a radio restart or lost coverage can leave the
        # network holding an undeliverable SMS until it hears "memory available" again); at most every 30 s.
        if getattr(self, '_sim2_ready_key', None) == key and (was or now - getattr(self, '_sim2_ready_at', -1e9) < 30):
            return
        self._sim2_ready_key, self._sim2_ready_at = key, now
        for frame in ('raw1 040703', 'raw1 02180300'):
            self.command(frame)
        print('SIM2 SMS and call service ready sent', flush=True)

    def sim2_home_fallback(self):
        # 1A: the module's paired home receipt can end invalid for some cards (seen with a Telekom SIM in slot 2:
        # home_v1 phase 4), which holds the attach profile and leaves the card in 2G. Then read SIM2's own IMSI once per
        # card with the stock request SIM1 already uses (0a02 GET, here on SIM2's port), derive the home network the
        # same way, and hand it to the same profile. No identifier is logged or stored.
        p = getattr(self.sim2, 'profile', None) if self.sim2 is not None else None
        if p is None or p.work != 'held' or p.home is not None or p.card is None or p.line is None:
            return
        t = getattr(self, '_home2_try', None)
        now = time.monotonic()
        if t is None or t[0] != p.card:
            floor = self._sec_head()
            self.command('raw1 0a0202')
            self._home2_try = [p.card, floor, now]
            return
        key, floor, at = t
        if now - at > 10:
            return
        for seq, r, data in _new_events(SEC, 0, boundary=True):
            if seq > floor and len(r) > 3 and r[2] == 'ipc1' and r[3] in ('0a02/2', '0a02/3'):
                t[2] = -1e9
                imsi = imsi_answer(data)
                home = home_plmn(imsi) if imsi else None
                if home and apn_auto(home):
                    p.work = None
                    p.allowed = set(p.allowed or ()) | {home}
                    p.publish(home)
                    print('SIM2 home network from its own IMSI', flush=True)
                else:
                    print('SIM2 home network unknown', flush=True)
                return

    def voice_sim2(self):
        try:
            if _read_text(VOICE_SIM_FILE).strip() != '2' or self.sim2 is None:
                return False
            ev = slot2_sample_now()
        except OSError:
            return False
        return ev is not None and ev.sample.status == 'READY' and ev.sample.cs in (2, 6)

    def call1_poll(self):
        # 1C: SIM2's CS call messages. An incoming call while no call exists makes SIM2 the call's line; the rest of
        # the existing CS call logic then runs unchanged, with its commands sent to SIM2's port by command().
        try:
            rows = _new_events(CALLS1, getattr(self, 'call1_seq', None) or 0, calls=True)
        except OSError:
            return
        if getattr(self, 'call1_seq', None) is None:
            self.call1_seq = rows[-1][0] if rows else 0
            return
        for seq, _, b in rows:
            if seq <= self.call1_seq:
                continue
            self.call1_seq = seq
            if len(b) >= 3 and self.sms_reply(1, seq, b[0] << 8 | b[1], b[2], b[3:]):
                continue
            if len(b) < 3 or b[0] != 2:
                continue
            cmd = b[0] << 8 | b[1]
            if getattr(self, 'call_lane', 0) != 1:
                if cmd != 0x0202 or self.call_current():
                    continue
                self.call_lane = 1
                print('SIM2 incoming call', flush=True)
            try:
                self.modem_message(cmd, b[2], b[3:])
            except Exception as e:
                print('SIM2 modem message failed:', type(e).__name__, flush=True)

    def modem_message(self, cmd, kind, d):
        if cmd == 0x0202:
            if self.ims_owns_voice() or not self.present:
                return
            print('incoming call', flush=True)
            if not self.call_current():
                path = self.call_add(1)
                PROPS[path][I + '.Call']['State'] = V('i', self.RINGING_IN)
                PROPS[path][I + '.Call']['StateReason'] = V('i', 2)
                self.ringing = path
                self.ask_list()
                GLib.timeout_add(700, self.announce, path)
                self.audio()
            elif self.cs_admit():
                # A repeated 0202 for one caller must never create a second object.
                if self.cs_query:
                    self.cs_recheck = True
                self.ask_list()
        elif cmd == 0x0206 and kind == 2:
            self.cs_list(d)
        elif cmd == 0x0205 and len(d) > 3:
            if self.ims_owns_voice():
                if d[3] == 4:
                    print('call end CS report ignored during IMS', 'mono_ms', time.monotonic_ns() // 1000000, flush=True)
                return
            live = self.call_live()
            if not live:
                return
            path = self.call_by_id(d[2])
            if path is None:
                if len(live) > 1 or self.calls[live[0]] is not None:
                    self.ask_list()
                    return
                path = live[0]
            incoming = self.call_value(path, 'Direction') == 1
            if d[3] == 4:
                self.announce(path)
                self.call_state(path, self.TERMINATED, 4)
                self.cs_changed()
                if len(live) > 1:
                    self.ask_list()
            elif (len(live) > 1 or self.cs_action or self.call_value(path) in (self.HELD, self.WAITING)):
                self.ask_list()
            elif d[3] == 3:
                self.call_state(path, self.ACTIVE, 3)
            elif not incoming and self.call_value(path) == 1:
                self.call_state(path, self.RINGING_OUT, 1)
            else:
                self.ask_list()
        elif cmd >> 8 == 2 and kind == 3 and cmd not in (0x0206, 0x0216):
            # A waiting call can have a separate indication. Read the list, never assume its payload.
            if self.cs_admit():
                self.ask_list()
        elif cmd == 0x8001 and len(d) >= 5:
            code = d[3] | d[4] << 8
            if d[:2] == b'\x02\x01' and code != 0x8000:
                for path in self.call_live():
                    if self.call_value(path, 'Direction') == 2 and self.call_value(path) == 1:
                        self.call_state(path, self.TERMINATED, 6)
            if d[:3] == b'\x0c\x07\x03':
                self.cs_verdict(code)
            if d[0] == 2 and d[1] == 8 and code != 0x8000:
                print('key tone refused by the modem: %04x' % code, flush=True)
            if d[0] == 4 and d[1] in (1, 10):
                self.sms_reply(0, self.call_seq, cmd, kind, d)
        elif cmd in (0x040a, 0x0401):
            self.sms_reply(0, self.call_seq, cmd, kind, d)

    def announce(self, path):
        if path in self.calls and path not in self.announced and self.call_value(path) != self.TERMINATED:
            self.announced.add(path)
            print('call announced to the desktop', flush=True)
            if self.persim is not None:
                self.persim.call_signal(path, 'CallAdded')
                return False
            self.emit(MODEM, I + '.Modem.Voice', 'CallAdded', V('(o)', (path,)))
        return False

    # -- messages
    def sms_list(self):
        if self.persim is not None:
            self.persim.publish_messages()
            return
        self.update(MODEM, I + '.Modem.Messaging', Messages=V('ao', list(self.sms)))

    def attach_secondary_store(self, store):
        # Explicit local dependency injection. No configuration or bus entry.
        try:
            line = _sms_line(self)
        except (OSError, ValueError, RuntimeError):
            return False
        if (self.persim is not None or
                not callable(getattr(store, 'begin', None)) or not callable(getattr(store, 'shutdown', None))
                or getattr(self, '_sms2', None) is not None
                or getattr(self, '_sms_pair_required', False)
                or hasattr(self, '_sms_pair_generation') or not _sms_settings(line) or line.active_query
                or not self.owns_bus_name or self.bus is None or self.bus.is_closed()):
            return False
        try:
            store.begin(self)
            if _Sms2Inbox.attach(self, store.source, store.authority, secondary_only=True, store=store):
                inbox = self._sms2
                inbox.refresh()
                if inbox.running:
                    return True
        except Exception:
            pass
        inbox = getattr(self, '_sms2', None)
        if inbox is not None and inbox.store is store:
            inbox.close()
        store.shutdown()
        return False

    def sms_poll(self):
        """Every stored message becomes an object; long ones when all their parts are there."""
        if getattr(self, 'outbox', None):
            self.sms_expire()
        plan = getattr(self, '_secondary_plan', None)
        if plan is not None:
            try:
                plan.drive(self)
            except Exception:
                # Quarantine this plan. Keep the existing primary reader alive.
                self._secondary_plan = None
                box = getattr(self, '_sms2', None)
                if box is not None and box.store is not None:
                    box.close()
        inbox = getattr(self, '_sms2', None)
        if inbox is not None:
            if inbox.store is not None:
                try:
                    inbox.store.stage()
                except Exception:
                    inbox.close()
            inbox.refresh()
            if not inbox.secondary_only:
                return True
        if getattr(self, '_sms_pair_required', False):
            return True
        self.mms.check()
        pushes = []
        known = {f for x in self.sms.values() for f in x.get('files', ())}
        parts = {}
        pending = INBOX.glob('*.hex') if INBOX.is_dir() else ()
        if known:
            pending = (f for f in pending if f not in known)
        for f in sorted(pending, key=lambda x: x.stat().st_mtime):
            # D18: the receiving SIM from the spool name; a SIM2 push never reaches SIM1's MMS bridge.
            lane = None if self.persim is None else sms_file_lane(f)
            try:
                raw = bytes.fromhex(f.read_text().strip())
                m = a22x_sms.decode(raw)
                if m['kind'] == 'SMS' and lane != 1 and self.mms.collect(pushes, f, m, raw):
                    continue
            except Exception:
                continue
            if m['kind'] != 'SMS':
                continue
            if self.sms_repeat(f, m):
                continue
            if self.persim is not None and lane is None:
                self.persim.note_unattributed()
            if m['group']:
                # A binary push may reuse a text SMS reference while MMS is inactive.
                key = (m['sender'], *m['group'][:2], m['part_format'])
                if self.persim is not None:
                    key += (lane or 0,)         # parts of one message come on one SIM
                parts.setdefault(key, {})[m['group'][2]] = (f, m)
            elif self.persim is not None:
                self.sms_received([f], m, m['text'], lane=lane or 0)
            else:
                self.sms_received([f], m, m['text'])
        self.mms.deliver(pushes)
        for key, got in parts.items():
            by_lane = {} if self.persim is None else {'lane': key[4]}
            if len(got) >= key[2]:
                order = [got[k] for k in sorted(got)]
                self.sms_received([f for f, m in order], order[0][1], ''.join(m['text'] for f, m in order),
                                  **by_lane)
            elif time.time() - max(f.stat().st_mtime for f, m in got.values()) > SMS_PART_WAIT:
                # parts that never came (lost, or the sender gave up): what came is shown, the gaps marked
                text = ''.join(got[k][1]['text'] if k in got else ' […] ' for k in range(1, max(got) + 1))
                text += ' […]' if max(got) < key[2] else ''
                print('long message shown without %d of its %d parts' % (key[2] - len(got), key[2]), flush=True)
                order = [got[k] for k in sorted(got)]
                self.sms_received([f for f, m in order], order[0][1], text, **by_lane)
        return True

    @staticmethod
    def _sms_key(m):
        return (m.get('sender'), m.get('time'), m.get('tz'), m.get('group'), m.get('part'), m.get('text'))

    def sms_repeat(self, f, m):
        # A network may deliver one message again with only TP-MMS (more messages) or the IPC id changed; the store's
        # file name covers the TPDU first octet, so the copy gets its own file. Same sender, centre time stamp, part
        # and text as a message already shown or read in the last 3 days: file it as read, never a second object.
        keys = getattr(self, '_sms_keys', None)
        if keys is None:
            keys = self._sms_keys = {}
            limit = time.time() - 3 * 86400
            for g in (READ.glob('*.hex') if READ.is_dir() else ()):
                try:
                    if g.stat().st_mtime >= limit:
                        key = self._sms_key(a22x_sms.decode(bytes.fromhex(g.read_text().strip())))
                        if self.persim is not None:
                            key += (sms_file_lane(g) or 0,)     # D18: never a copy across the two SIMs
                        keys[key] = g.name
                except Exception:
                    continue
        if m.get('time') is None or not m.get('sender'):
            return False
        key = self._sms_key(m)
        if self.persim is not None:
            key += (sms_file_lane(f) or 0,)
        first = keys.setdefault(key, f.name)
        if first == f.name:
            return False
        try:
            READ.mkdir(parents=True, exist_ok=True)
            os.replace(f, READ / f.name)
        except OSError:
            return True
        print('repeated SMS delivery filed as read', flush=True)
        return True

    def sms_received(self, files, m, text, *, data=None, paired=None, lane=0):
        # Use the service centre's own time zone when present, including UTC.
        tz = m.get('tz')
        zone = time.strftime('%z')[:3] if tz is None else '%s%02d:%02d' % ('-' if tz < 0 else '+', abs(tz) // 60, abs(tz) % 60)
        when = m['time'].replace(' ', 'T') + zone if m['time'] else ''
        props = dict(SMS_PROPS, Number=V('s', m['sender']), Text=V('s', text), Timestamp=V('s', when))
        if data is not None:
            props['Data'] = V('ay', data)
        if paired is not None:
            # Stage ordinary D3 properties before either modem becomes visible.
            _sms_check(type(paired) is _Sms2Inbox and paired.d is self
                       and self._sms2 is paired and not files and data is None)
            return props
        path = self.add('Sms', props)
        self.sms[path] = {'files': files}
        if data is not None:
            self.sms[path]['mms'] = True
        if self.persim is not None:
            self.persim.own(path, lane, None)       # D18: listed and announced on the receiving SIM's modem
            self.sms_list()
            self.persim.message_signal(path, 'Added', V('(ob)', (path, True)))
            return
        self.sms_list()
        self.emit(MODEM, I + '.Modem.Messaging', 'Added', V('(ob)', (path, True)))

    def message_call(self, path, iface, method, args, invocation=None):
        if iface == I + '.Sms':
            if method != 'Send':
                raise PerSimRefused('Unsupported', 'SMS storage is not implemented')
            if path not in self.sms or path not in PROPS:
                raise PerSimRefused('NotFound', 'unknown message')
            p, record = PROPS[path][iface], self.sms[path]
            if p['State'].unpack() == 4:
                raise PerSimRefused('InProgress', 'message submission in progress')
            if p['PduType'].unpack() != 2 or p['State'].unpack() or record.get('attempted'):
                raise PerSimRefused('WrongState', 'SMS is not an unsent draft')
            if self.persim is not None:
                self.persim.check_send(path)
                lane = self.persim.lane_of(path)
            else:
                lane = record['lane']
            if lane in self.sms_uncertain:
                raise PerSimRefused('WrongState', 'a previous submission on this line is unresolved')
            if not self.owns_bus_name or not self.present or self.blocked:
                raise PerSimRefused('WrongState', 'radio is unavailable')
            ref = (self.ref + 1) & 255
            try:
                kind, minutes = p['Validity'].unpack()
                units = a22x_sms.encode(p['Number'].unpack(), p['Text'].unpack(), ref,
                                         validity=minutes if kind else None, report=p['DeliveryReportRequest'].unpack())
            except ValueError:
                raise PerSimRefused('InvalidArgs', 'invalid SMS submission') from None
            self.ref = ref
            record.update(attempted=True, invocation=invocation, deadline=self.sms_clock() + self.SMS_TIMEOUT)
            self.update(path, iface, State=V('u', 4))
            self.outbox.extend((path, u, k == len(units) - 1) for k, u in enumerate(units))
            self.send_next()
            return None
        if method == 'List':
            inbox = getattr(self, '_sms2', None)
            if inbox is not None:
                inbox.valid()
            if self.persim is not None:
                return V('(ao)', (self.persim.messages_on(self.persim.lane_for(path)),))
            return V('(ao)', (list(self.sms),))
        if method == 'Create' and self.persim is not None:
            return self.persim.create_message(path, args)
        if method == 'Create':
            path = self.add('Sms', sms_draft(args[0]))
            self.sms[path] = {'attempted': False, 'lane': 1 if self.voice_sim2() else 0}
            self.sms_list()
            self.emit(MODEM, I + '.Modem.Messaging', 'Added', V('(ob)', (path, False)))
            return V('(o)', (path,))
        if method == 'Delete':
            inbox = getattr(self, '_sms2', None)
            if self.persim is not None:
                self.persim.check_delete(path, args[0])
            if inbox is not None and args[0] in inbox.primary:
                return inbox.dismiss_primary(args[0])
            if args[0] not in self.sms:
                raise PerSimRefused('NotFound', 'unknown message')
            if any(item[0] == args[0] for item in self.outbox):
                raise PerSimRefused('InProgress', 'message submission in progress')
            modems = None
            if self.persim is not None:
                modems = self.persim.modems_of(args[0])
            x = self.sms.pop(args[0], None)
            if x is not None:
                if x.get('files'):
                    READ.mkdir(mode=0o700, exist_ok=True)
                for f in x.get('files', ()):        # the messages program has it now; the original stays on the phone
                    f.rename(READ / f.name)
                self.mms.forget(x.get('files', ()))
                self.sms_list()
                if modems is not None:
                    self.persim.message_signal(args[0], 'Deleted', V('(o)', (args[0],)), modems)
                else:
                    self.emit(MODEM, I + '.Modem.Messaging', 'Deleted', V('(o)', (args[0],)))
                self.remove(args[0])
            return None
        raise PerSimRefused('Unsupported', 'unsupported messaging operation')

    # A Send response confirms acceptance by the modem, never handset delivery.
    # A request without an attributable reply becomes UNKNOWN and is not retried.
    SMS_TIMEOUT = 30.0
    sms_clock = staticmethod(lambda: time.clock_gettime(time.CLOCK_BOOTTIME))

    def sms_finish(self, path, success, ref=0, error='Failed'):
        record = self.sms.get(path)
        if record is None or 'deadline' not in record:
            return
        record.pop('deadline')
        invocation = record.pop('invocation', None)
        self.update(path, I + '.Sms', State=V('u', 5 if success else 0),
                    MessageReference=V('u', ref if success else 0))
        if invocation is not None:
            if success:
                invocation.return_value(None)
            else:
                message = ('SMS result is unknown. Do not retry automatically.' if error in ('Timeout', 'Aborted')
                           else 'SMS submission did not succeed')
                invocation.return_dbus_error(I + '.Error.Core.' + error, message)

    def sms_abort_queue(self, error):
        if self.sms_pending is not None and self.sms_pending[2] == 1:
            self.sms_uncertain.add(self.sms_pending[1])
        self.sms_pending = None
        queue, self.outbox = self.outbox, []
        self.sms_lane = 0
        for path in dict.fromkeys(item[0] for item in queue):
            self.sms_finish(path, False, error=error)

    def sms_expire(self):
        if not self.owns_bus_name or not self.present or self.blocked:
            self.sms_abort_queue('Aborted')
            return
        now = self.sms_clock()
        if self.sms_pending is not None:
            item, lane, _, _ = self.sms_pending
            path = item[0]
            if not self.outbox or item is not self.outbox[0]:
                self.sms_abort_queue('Aborted')
                return
            if now >= self.sms[path]['deadline']:
                self.sms_abort_queue('Timeout')
                return
            if self.persim is not None:
                try:
                    self.persim.require(lane, self.persim.owner_of[path][1])
                except (KeyError, OSError, PerSimRefused):
                    self.sms_abort_queue('Aborted')
                    return
        for path in dict.fromkeys(item[0] for item in self.outbox):
            if now >= self.sms[path]['deadline']:
                self.outbox = [x for x in self.outbox if x[0] != path]
                self.sms_finish(path, False, error='Timeout')

    def sms_floor(self, lane):
        # Ignore even a well-formed stale response buffered *before* this request.
        # Reading the existing passive ring leaves the call cursor untouched.
        cursor = getattr(self, 'call1_seq', None) if lane else self.call_seq
        if cursor is None:
            raise OSError('SMS event reader unavailable')
        events = _new_events(CALLS1 if lane else CALLS, 0, calls=True, boundary=True)
        return max(cursor, events[-1][0] if events else 0)

    def send_next(self):
        if self.sms_pending is not None:
            return
        while self.outbox:
            lane = self.persim.next_lane() if self.persim is not None else self.sms[self.outbox[0][0]]['lane']
            if lane is None:
                break
            item = self.outbox[0]
            path, unit, last = item
            if self.sms_clock() >= self.sms[path]['deadline'] or lane in self.sms_uncertain:
                self.outbox = [x for x in self.outbox if x[0] != path]
                self.sms_finish(path, False, error='Timeout' if lane not in self.sms_uncertain else 'WrongState')
                continue
            if not self.owns_bus_name or self.blocked or not self.present:
                self.sms_abort_queue('Aborted')
                return
            gen = self.persim.owner_of[path][1] if self.persim is not None else None
            self.sms_lane = lane
            centre = self.centre2 if lane else self.centre
            if self.sms_centres.get(lane) != gen:
                centre = None
            prefix = 'raw1 ' if lane else 'raw '
            request, kind = '040a02', 10
            if centre:
                body = centre + unit
                request = '040101' + (bytes([2, 2 if last else 1, 2, len(body)]) + body).hex()
                kind = 1
            try:
                floor = self.sms_floor(lane)
                if self.persim is not None:
                    self.persim.require(lane, gen)
                self.sms_pending = item, lane, kind, floor
                self.command(prefix + request)
            except (OSError, RuntimeError, ValueError):
                self.sms_abort_queue('Aborted')
            return
        self.sms_lane = 0

    def sms_reply(self, lane, sequence, cmd, kind, data):
        if cmd not in (0x040a, 0x0401) and not (cmd == 0x8001 and len(data) >= 5 and data[0] == 4):
            return False
        pending = getattr(self, 'sms_pending', None)
        if pending is None:
            return True
        item, target, request, floor = pending
        if lane != target or sequence is None or sequence <= floor:
            return True
        self.sms_expire()
        if self.sms_pending is not pending:
            return True
        if cmd == 0x8001:
            if data[1] == request and int.from_bytes(data[3:5], 'little') != 0x8000:
                self.sent(False)
        elif cmd == 0x040a and request == 10 and kind == 2:
            if len(data) < 12 or not 1 <= data[0] <= 11:
                self.sent(False)
                return True
            centre = data[:data[0] + 1]
            if lane:
                self.centre2 = centre
            else:
                self.centre = centre
            self.sms_centres[lane] = self.persim.owner_of[item[0]][1] if self.persim is not None else None
            self.sms_pending = None
            self.send_next()
        elif cmd == 0x0401 and request == 1 and kind == 3 and len(data) >= 4:
            self.sent(int.from_bytes(data[1:3], 'little') == 0, data[3])
        return True

    def sent(self, ok, ref=0):
        pending = self.sms_pending
        if pending is None or not self.outbox or self.outbox[0] is not pending[0]:
            return
        self.sms_pending = None
        path, _, last = self.outbox.pop(0)
        if not ok:
            self.outbox = [x for x in self.outbox if x[0] != path]
        if last or not ok:
            self.sms_finish(path, ok, ref)
        self.send_next()

    # -- SIM lock
    def sim_lock(self):
        """ModemManager's lock value for SIM1 from the modem's last PIN status (1: none or not reported yet)."""
        try:
            for line in _read_text(SIM_STATUS).splitlines():
                f = line.split()
                if len(f) > 1 and f[0] == 'SIM1':
                    return LOCKS.get(f[1], 1)
        except OSError:
            pass
        return 1

    def sim_call(self, method, args, inv):
        """SendPin / SendPuk: one IPC_SEC_PIN_STATUS SET (type PIN1; pin1 = PIN, or PUK and pin2 = the new PIN), as
        libsamsung-ipc builds it. The module does not pass the modem's verdict on, so the answer is the PIN status the
        modem reports afterwards: READY within a few seconds, or still locked = refused. Never repeated by itself: each
        refusal costs one of the SIM's few tries. The codes are not written anywhere."""
        if method not in ('SendPin', 'SendPuk'):
            inv.return_dbus_error(I + '.Error.Core.Unsupported', 'Not supported on this modem yet')
            return
        if getattr(self, 'unlocking', False):
            inv.return_dbus_error(I + '.Error.Core.InProgress', 'An unlock attempt is on its way')
            return
        lock = self.sim_lock()
        want = 2 if method == 'SendPin' else 4
        if lock != want:
            inv.return_dbus_error(I + '.Error.Core.WrongState',
                                  'The SIM does not ask for a %s now' % ('PIN' if want == 2 else 'PUK'))
            return
        if method == 'SendPin':
            first, second = args[0], ''
            ok = first.isdigit() and 4 <= len(first) <= 8
        else:
            first, second = args
            ok = first.isdigit() and len(first) == 8 and second.isdigit() and 4 <= len(second) <= 8
        if not ok:
            inv.return_dbus_error(I + '.Error.Core.InvalidArgs', 'A PIN has 4 to 8 digits, a PUK 8')
            return
        a, b = first.encode(), second.encode()
        data = bytes([3, len(a), len(b)]) + a.ljust(8, b'\0') + b.ljust(8, b'\0')
        try:
            self.command('raw 050103' + data.hex())
        except (OSError, RuntimeError):
            inv.return_dbus_error(I + '.Error.Core.Failed', 'The modem did not take the command')
            return
        self.unlocking = True
        print('SIM', 'PIN' if want == 2 else 'PUK', 'sent', flush=True)
        t0 = time.monotonic()

        def wait():
            lock = self.sim_lock()
            if lock == 1 or time.monotonic() - t0 > 8:
                self.unlocking = False
                self.poll()
                if lock == 1:
                    print('SIM unlocked', flush=True)
                    inv.return_value(None)
                else:
                    print('SIM still locked', flush=True)
                    inv.return_dbus_error(I + '.Error.MobileEquipment.IncorrectPassword', 'Incorrect PIN or PUK')
                return False
            return True
        GLib.timeout_add(250, wait)

    # -- modem
    def set_modes(self, allowed, save=True):
        """2G / 3G / 4G / 5G as chosen in the settings; the modem keeps it until it restarts, this file over that."""
        if allowed not in MODES:
            raise RuntimeError('this combination of networks is not offered')
        self.command('raw 080a03%02x' % MODES[allowed])
        if save:
            MODE_FILE.write_text('%d\n' % allowed)
        self.update(MODEM, I + '.Modem', CurrentModes=V('(uu)', (allowed, 0)))
        print('networks', {0x02: '2G', 0x06: '2G 3G', 0x0e: '2G 3G 4G', 0x1e: '2G 3G 4G 5G'}[allowed], flush=True)

    def radio(self):
        """Airplane mode switches the modem's radio off (IPC_PWR_PHONE_STATE LPM, as stock Android), and on again
        when it ends. Calls and messages stop meanwhile; the cellular tile alone only switches mobile data."""
        blocked = airplane()
        if blocked != self.blocked:
            self.blocked, self.blocked_at = blocked, time.monotonic()
        want = os.path.exists(SWITCH) and blocked and (os.path.exists(RADIO_OFF) or abs(self.off_at - self.blocked_at) < 6)
        if want == os.path.exists(RADIO_OFF):
            return
        if want and self.ims_proc is not None and self.ims_proc.poll() is None:
            # Give deregistration a chance on the current bearer before taking down the radio. An
            # unreachable network must not keep the radio enabled beyond this short grace period.
            self.ims_stop()
            if time.monotonic() - self.ims_stop_at < 3:
                return
        try:
            self.command('raw 0107010100' if want else 'raw 0107010202')
        except (OSError, RuntimeError) as e:
            print('radio:', type(e).__name__, file=sys.stderr)
            return
        if want:
            open(RADIO_OFF, 'w').close()
        else:
            os.unlink(RADIO_OFF)
        if isinstance(self.sim2, AutomaticSecond):
            self.sim2.flight_changed(want)
        print('radio', 'off (airplane mode)' if want else 'on', flush=True)

    def enable(self, on):
        """The tile's switch: off takes the mobile interface down, the modem stays registered."""
        if on == (not os.path.exists(SWITCH)):
            return
        self._nm_forget()
        if on:
            os.unlink(SWITCH)
        else:
            open(SWITCH, 'w').close()
            self.off_at = time.monotonic()
            if self.data2 is not None:
                self.data2.cancel_prepare()
            self.disconnect()
        print('mobile data', 'on' if on else 'off', flush=True)
        self.radio()
        self.poll()

    def poll(self):
        if self.radio_events is not None:
            self.radio_events.check()
        self.bluetooth_poll()
        try:
            self.bt_auto()
        except (RuntimeError, OSError, KeyError, TypeError) as e:
            print('call audio: automatic Bluetooth', type(e).__name__, flush=True)
        try:
            s = {}
            for w in _read_text(STATE).split():
                k, _, v = w.partition('=')
                s[k] = int(v, 0)
        except (OSError, ValueError):
            if self.sim2 is not None:
                self.sim2.poll(self.bus, {})
            self.ims_stop()
            self.set_present(False)
            return True
        self.radio()
        plmn = ''
        try:
            plmn = re.findall(r'"PLMN":"(\d{5,6})', _read_text(REPORTS))[-1]
        except (OSError, IndexError):
            pass
        reg = s.get('registered', 0) != 0
        act = s.get('act')
        tech = (LTE | (NR if s.get('scg') == 1 else 0)) if act == 33 else SIPC_2G.get(act, 0)
        if self.connected() and not os.path.exists('/sys/class/net/' + IFACE):
            self.disconnect(poll=False)
        up = self.connected()
        lock = self.sim_lock()
        self.update(MODEM, I + '.Modem', UnlockRequired=V('u', lock))
        state = self._primary_state(reg, up)
        if lock != 1:
            # the SIM asks for its PIN (or PUK): the modem is shown, locked, so that the desktop asks for the code
            state = LOCKED
            self.update(MODEM, I + '.Modem', State=V('i', state))
            self.set_present(True)
        old = PROPS[MODEM][I + '.Modem']['State'].unpack()
        if os.path.exists(SWITCH):
            if getattr(self, '_nm_bound', None) is not None:
                self._nm_forget()
            if self.connected():
                self.disconnect(poll=False)
        self.update(MODEM, I + '.Modem', AccessTechnologies=V('u', tech if reg else 0), State=V('i', state),
                    SignalQuality=V('(ub)', quality(reg, s)))
        self.update(MODEM, I + '.Modem.Modem3gpp',
                    RegistrationState=V('u', {2: 1, 6: 5}.get(s.get('state'), 1) if reg else 2),
                    OperatorName=V('s', (OPERATOR or operator(plmn)) if reg and plmn else ''),
                    OperatorCode=V('s', plmn if reg else ''), PacketServiceState=V('u', 2 if reg else 1))
        if old != state and self.present:
            self.emit(MODEM, I + '.Modem', 'StateChanged', V('(iiu)', (old, state, 0)))
        # NetworkManager connects as soon as it sees a modem and gives up after a few failures: show it when the data
        # session is open.
        # When the modem closes the session (radio off, the network, a sleep, GSM without this access point), the module
        # opens it again. Meanwhile the bearer is down; once the session is back, NetworkManager is asked to connect,
        # because it stops trying by itself after a few refusals.
        self.sim_identity()
        self.mms.check()
        self.cb_setup()
        self.apn_sync()
        session = (s.get('pdn') == 5 and os.path.exists('/sys/class/net/%s/ifalias' % IFACE)
                   and self._fresh_primary_data(s))
        # On first registration the PDN and netdev may precede the alias
        # contents. Allow the existing fast poll a brief window to observe
        # an address. Never hide an existing modem or hold voice indefinitely.
        if session and not self.present and not any(session_addresses()):
            now = time.monotonic()
            if self._first_alias_until is None:
                self._first_alias_until = now + 1.0
            if now < self._first_alias_until:
                session = False
        else:
            self._first_alias_until = None
        self.session = session
        self.check_data_policy()
        if not self.ims_lane():
            self.volte_iface()
        if self.owns_bus_name:
            self.ims_poll()
            self.volte_cleanup()
        if session and self.connected() and session_addresses() != getattr(self, 'bearer_addresses', None):
            # the session was opened again with other addresses (another access point, a reopen between two looks):
            # the bearer goes down, and NetworkManager is asked to connect again with the new ones
            print('the data session has other addresses now', flush=True)
            self._withdraw_internet(keep_session=True)
            self.asked_at = time.monotonic() - 16        # NetworkManager is asked again in some 4 s
        if session:
            self.set_present(True)
            if self.connected() and self.owns_bus_name:
                self._nm_remember()
            if not self.connected() and not os.path.exists(SWITCH) and time.monotonic() - self.asked_at > 20:
                self.asked_at = time.monotonic()
                self.nm_up()
        elif self.connected():
            self._withdraw_internet()
            self.nm_down()      # NetworkManager does not always follow the bearer: its addresses are gone
        if self.sim2 is not None:
            self.sim2.poll(self.bus, s)
        if getattr(self, 'data2', None) is not None:
            try:
                self.data2.poll()
            except Exception as e:
                print('SIM2 data plane:', type(e).__name__, flush=True)
        try:
            self.sim2_service_ready()
        except Exception as e:
            print('SIM2 ready frames:', type(e).__name__, flush=True)
        try:
            self.sim2_home_fallback()
        except Exception as e:
            print('SIM2 home fallback:', type(e).__name__, flush=True)
        try:
            self.data_sim_poll(s)
        except Exception as e:      # never stop the main poll over the data SIM choice
            tb = e.__traceback__
            while tb.tb_next:
                tb = tb.tb_next
            print('data SIM:', type(e).__name__, tb.tb_lineno, flush=True)
        if self.authority is not None and self.authority.last is not None:
            try:
                self.authority.refresh()
            except GLib.Error:
                pass
        return True

    # -- 1D: data SIM selection (module n077+ data_lane). The module performs the stock switch (0816 GET/SET on the new
    # SIM's port, close the old session, define/activate on the new port); this side only decides and reconnects NM.
    def _primary_state(self, reg, up):
        # 1E: a published bearer is an active connection. NM must have seen CONNECTED, or the
        # bearer's withdrawal (CONNECTED -> lower) never ends its device's link.
        if os.path.exists(SWITCH):
            return DISABLED
        if up and (reg or getattr(self, 'data2', None) is not None):
            return CONNECTED
        return REGISTERED if reg else SEARCHING

    def _data_lane(self):
        try:
            words = _read_text(DATA_LANE).split()
        except (OSError, UnicodeError, TypeError):
            return None
        required = ('lane', 'phase', 'want', 'step', 'fail', 'switches')
        kv = {}
        for word in words:
            key, _, value = word.partition('=')
            if key in required:
                if key in kv or not re.fullmatch(r'[0-9]{1,10}', value):
                    return None
                kv[key] = int(value)
        if len(kv) == len(required) and kv['lane'] in (0, 1):
            return kv
        return None

    def _sim2_data_card(self):
        try:
            ev = slot2_sample_now()
        except OSError:
            return None
        if ev is None or ev.sample.status != 'READY' or ev.sample.ps not in (2, 6):
            return None
        card = LocalSlot2.witness(ev)
        profile = getattr(self.sim2, 'profile', None)
        # Leave the attach profile of a new card its own turn first (D5 order). Any registered PS technology counts:
        # a CS call on SIM2 falls back to 2G (CSFB) and must not move the data to SIM1.
        if profile is not None and (profile.card != card or profile.work not in ('resolved', 'submitted')):
            return None
        return card

    def _sim2_apn(self):
        profile = getattr(self.sim2, 'profile', None)
        home = getattr(profile, 'home', None)
        wanted = apn_auto(home) if home else None
        if not wanted:
            return None
        names = {v: k for k, v in APN_TYPES.items()}
        kind, apn, user, pw = wanted
        if kind not in names or not re.fullmatch(r'[\x21-\x7e]{1,99}', apn):
            return None
        words = [names[kind], apn]
        if user or pw:
            words += [user or '-', pw or '-']
        return '1 ' + ' '.join(words)

    def data_sim_poll(self, s):
        lane = self._data_lane()
        selected = data_choice()
        if (lane is None or not self.present or selected is None or lane['want']
                or os.path.exists(RADIO_OFF) or os.path.exists(SWITCH)):
            self._data2_since = None
            return
        now = time.monotonic()
        card = self._sim2_data_card() if selected == 1 and self.sim2 is not None else None
        if card is not None:
            if card != getattr(self, '_data2_card', None) or getattr(self, '_data2_since', None) is None:
                self._data2_since = now
            self._data2_card = card
        else:
            self._data2_since = None
        # Never change subscriptions on a loss of PS, during CSFB, or while the
        # chosen SIM is still coming up. Only an explicit change selects a backup.
        if selected == 1 and lane['lane'] == 0 and (card is None or now - self._data2_since < 10):
            return
        target = selected
        last = getattr(self, '_data_switch_at', -1e9)
        if target != lane['lane']:
            if now - last < (120 if lane['fail'] > 1 else 30):
                return
            text = self._sim2_apn() if target == 1 else '0'
            if (text and data_choice() == target and self._data_lane() == lane
                    and (target == 0 or self._sim2_data_card() == card)):
                self._data_switch_at = now
                try:
                    with open(DATA_LANE, 'w') as f:
                        f.write(text)
                    print('data SIM %d selected' % (2 if target else 1), flush=True)
                    if getattr(self, 'data2', None) is not None:
                        self.data2.switched(lane['lane'])
                    request = getattr(getattr(self, 'data2', None), 'pending', None)
                    self._data_reconnect = None if target == 1 and request and request.link else [now + 3, 3]
                except OSError as e:
                    print('data SIM switch refused:', e.errno, flush=True)
            return
        # After a switch the session has new addresses: the bearer was withdrawn and NetworkManager does not come back
        # by itself (reason 39). Ask it once the module reports the session up, at most 3 times, 20 s apart.
        # 1E: ask the NM device of the SIM that now owns the lane, unless that SIM's mobile data is off.
        pending = getattr(self, '_data_reconnect', None)
        if getattr(self, 'data2', None) is not None:
            if target == 1 and getattr(self.data2, 'pending', None) is not None:
                return
            argv, up, wanted = self.data2.reconnect_target(lane)
        else:
            argv, up, wanted = ['nmcli', 'device', 'connect', IFACE], self.connected(), True
        if (pending and pending[1] > 0 and now >= pending[0] and data_owner(lane) == target and self.session
                and not up and not os.path.exists(SWITCH)):
            if not wanted:
                self._data_reconnect = None
                return
            proc = getattr(self, '_data_nm_proc', None)
            if proc is not None and proc.poll() is None:
                return
            pending[0], pending[1] = now + 20, pending[1] - 1
            self._data_nm_proc = subprocess.Popen(argv, stdin=subprocess.DEVNULL,
                                                  stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            print('data reconnect requested', flush=True)
        elif pending and up:
            self._data_reconnect = None

    def sync_primary_sim(self, state):
        """Keep the modem and bearer alive across a tray change. No SIM2 route."""
        if state in ('CARD_NOT_PRESENT', 'CARD_ERROR', 'ABSENT'):
            available = False
        elif state in ('READY', 'PIN_REQUIRED', 'PUK_REQUIRED', 'CARD_BLOCKED', 'SIM_LOCK_REQUIRED',
                       'LOCKED') or state in _CARD_LABELS and state.startswith('LOCK_'):
            available = True
        else:
            # No report, an incomplete read, or initialisation alone cannot
            # recreate the old SIM, nor count as a fresh insertion.
            return False
        inserted = self.primary_missing and available
        self.primary_missing = not available
        if not available:
            self._nm_forget()
            if self._data_removed_ms is None:
                self._data_removed_ms = time.monotonic_ns() // 1000000
                self._withdraw_internet()
        path = SIM if available else '/'
        if PROPS[MODEM][MM_MODEM]['Sim'].unpack() == path:
            return inserted
        if available and self.present and self.sim_id is None:
            # A client reacting to PropertiesChanged must be able to GetAll
            # immediately. Retry an unavailable export on the next poll only.
            try:
                self.sim_id = self.export(SIM, MM_SIM, XML[MM_SIM]) or None
            except (GLib.Error, RuntimeError, ValueError):
                self.sim_id = None
            if self.sim_id is None:
                return inserted
        if available:
            self.update(SIM, MM_SIM, Active=V('b', True))
        else:
            self.update(SIM, MM_SIM, Active=V('b', False), Imsi=V('s', ''),
                        OperatorIdentifier=V('s', ''), OperatorName=V('s', ''))
        self.update(MODEM, MM_MODEM, Sim=V('o', path), SimSlots=V('ao', [path]))
        if not available and self.sim_id is not None:
            self.bus.unregister_object(self.sim_id)
            self.sim_id = None
        return inserted

    def sim_identity(self):
        """Asks the modem for the IMSI once the SIM is ready (0a02 GET) and takes the home network from the answer in
        a22x_sms/sec; then the SIM shows its operator, and the access point follows it. The IMSI is never logged."""
        # A SIM taken out while the phone runs (hot swap): what came from it is forgotten, so that the next one gets
        # its own home network, access point and alert channels (the open session is then opened again with them)
        try:
            state = next((l.split()[1] for l in _read_text(SIM_STATUS).splitlines() if l.split()[:1] == ['SIM1']), '')
        except (OSError, IndexError):
            state = ''
        absent = ('CARD_NOT_PRESENT', 'CARD_ERROR', 'ABSENT')
        prev, self.sim_prev = getattr(self, 'sim_prev', None), state
        if state != 'READY':
            self.initial_pending = None
        if prev == 'READY' and state != 'READY':
            if self.persim is not None:
                # D18: a later READY may be another card. Objects made for this one lose their SIM.
                self.sim1_gen += 1
                self.centre = None
            self._nm_forget()
            # A subsequent READY may belong to another SIM.
            if CB_PROFILE_MODE == 'local-v1':
                self._cb_after = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
            self.volte_can_fallback = False
            self.ussi_reset()
        if self.sync_primary_sim(state) and not os.path.exists(RADIO_OFF):
            # a SIM put in while the phone runs: the radio off and on, so that the modem selects a network afresh
            # (a refusal of LTE under the previous SIM, e.g. roaming without voice over LTE, otherwise stays)
            print('SIM put in: radio restarted for a new network selection', flush=True)
            try:
                self.command('raw 0107010100')
                GLib.timeout_add(3000, self.radio_back_on)
            except (OSError, RuntimeError) as e:
                print('radio:', type(e).__name__, flush=True)
        if state in absent and (self.imsi_received or self.imsi_seq is not None or getattr(self, 'cb_done', False)):
            print('SIM taken out: its network and access point forgotten', flush=True)
            self.home, self.imsi_seq, self.imsi_at = None, None, -1e9
            self.imsi_received = False
            self.cb_done = False
            self.cb_pending, self.cb_seq = None, None
            self.cb_pages.clear()
            self.cb_seen.clear()
            self.apn_written, self.apn_at = None, -1e9
        if self.imsi_received:
            return
        if state != 'READY' or self.sim_lock() != 1:
            self.imsi_seq, self.imsi_at = None, -1e9
            return
        if self.imsi_seq is not None:
            try:
                rows = _new_events(SEC, 0, boundary=True)
                if (rows[-1][0] if rows else 0) < self.imsi_high:
                    self.imsi_seq = None
                for seq, r, data in rows:
                    if seq <= self.imsi_high:
                        continue
                    if seq != self.imsi_high + 1:
                        self.imsi_seq, self.imsi_high = None, rows[-1][0]
                        break
                    self.imsi_high = seq
                    if r[2] == 'ipc0' and r[3] in ('0a02/2', '0a02/3'):
                        imsi = imsi_answer(data)
                        if imsi:
                            self.home = home_plmn(imsi)
                            self.imsi_received = True
                            self.update(SIM, I + '.Sim', Imsi=V('s', imsi), OperatorIdentifier=V('s', self.home or ''),
                                        OperatorName=V('s', operator(self.home) if self.home else ''))
                            return
            except (OSError, ValueError):
                pass
        # Keep draining an earlier answer, but never let a new identity
        # command block the main loop while a USSD/USSI method is waiting.
        if getattr(self, 'ussd_inv', None) is not None:
            return
        if time.monotonic() - self.imsi_at < 30:
            return
        self.imsi_seq = None
        try:
            floor = self._sec_head()  # Read only. Do not advance the other SEC consumers.
            if floor < self.imsi_high:
                return
            self.imsi_high = floor
            self.command('raw 0a0202')
            self.imsi_seq = floor
            self.imsi_at = time.monotonic()
        except (OSError, RuntimeError):
            pass

    def initial_check(self, want, cur):
        """One LTE profile update after a confirmed automatic CID1 change on a legacy network."""
        todo = getattr(self, 'initial_pending', None)
        if not todo:
            return
        home, name, revision = todo
        if (home != self.home or self.sim_prev != 'READY' or not self.imsi_received or
                cur.get('set') != revision or cur.get('apn') != name or
                any(cur.get(k) != v for k, v in (('pending', '0'), ('reopen', '0'), ('auth', '0x00'),
                                                  ('type', '0x06'), ('user_len', '0'), ('pass_len', '0')))):
            self.initial_pending = None
            return
        profile = initial_profile(home, want)
        if profile is None:
            self.initial_pending = None
            return
        if (not self.owns_bus_name or os.path.exists(RADIO_OFF) or os.path.exists(SWITCH)
                or self.call_current() or self.ims_owns_voice() or self.ims_registered or self.ims_stopping
                or self.voice or self.outbox or self.mms.context is not None
                or self.ussd_inv is not None or self.ussi_id is not None
                or PROPS[MODEM][I + '.Modem.Modem3gpp.Ussd']['State'].unpack() != 1
                or not PROPS[MODEM][I + '.Modem']['CurrentModes'].unpack()[0] & 8):
            return
        try:
            state = dict(w.split('=', 1) for w in _read_text(STATE).split())
            first = int(state['t_first'])
            # Do not race the boot profile or interrupt a working LTE registration.
            if first <= 0 or time.monotonic_ns() // 1000000 < first + 16000:
                return
            if (state['act'] == '33' and state['state'] in ('2', '6') and int(state['registered']) & 8):
                self.initial_pending = None
                return
            if (state['state'] not in ('2', '6') or int(state['act']) not in SIPC_2G
                    or state['registered'] != '12' or state['pdn'] != '5'
                    or any(state[k] != '0' for k in ('blocked', 'stop', 'finished', 'error', 'sms_bad'))
                    or state['sms_seen'] != state['sms_acked']):
                return
            card, = (w.split()[1] for w in _read_text(SIM_STATUS).splitlines() if w.split()[:1] == ['SIM1'])
            fresh = dict(w.split('=', 1) for w in _read_text(APN_CTL).split())
            if card != 'READY' or fresh != cur or os.path.lexists(APN_FILE):
                self.initial_pending = None
                return
        except (OSError, ValueError, IndexError, KeyError):
            return
        # A write may have reached the modem even on an error. Do not retry blindly.
        self.initial_pending = None
        try:
            self.command('raw 0d2503' + profile.hex())
            print('automatic LTE profile submitted', flush=True)
        except (OSError, RuntimeError) as error:
            print('automatic LTE profile:', type(error).__name__, flush=True)

    def apn_sync(self):
        """Gives the configured access point to the module when its own differs; an open session is then closed and
        opened again with it (n059+; older modules have no apn file)."""
        want = apn_wanted(self.home)
        if not want:
            self.initial_pending = None
            return
        try:
            cur = dict(w.split('=', 1) for w in _read_text(APN_CTL).split() if '=' in w)
        except OSError:
            return
        t, apn, user, pw = want
        same = (int(cur.get('type', '0'), 16) == t and cur.get('apn') == apn and int(cur.get('user_len', -1)) == len(user)
                and int(cur.get('pass_len', -1)) == len(pw))
        if cur.get('pending') == '1':
            return
        if same:
            self.initial_check(want, cur)
            return
        self.initial_pending = None
        name = {v: k for k, v in APN_TYPES.items()}[t]
        line = '%s %s %s %s%s' % (name, apn, user or '-', pw or '-', ' reopen' if self.session else '')
        if line == self.apn_written and time.monotonic() - self.apn_at < 60:
            return                          # the same again at most once a minute (also when the module refused it)
        self.apn_written, self.apn_at = line, time.monotonic()
        try:
            with open(APN_CTL, 'w') as f:
                f.write(line)
            # Only a successfully queued change can qualify for initial-profile sync.
            # Older interfaces and the future epoch-aware interface own their own policy.
            self.initial_pending = None
            count = cur.get('set', '')
            if ('epoch' not in cur and count.isascii() and count.isdecimal() and len(count) <= 10
                    and int(count) < 0xffffffff and initial_profile(self.home, want) is not None):
                self.initial_pending = self.home, apn, str(int(count) + 1)
            print('access point given to the module:', name, '(reopen)' if self.session else '', flush=True)
        except OSError as e:
            print('access point:', type(e).__name__, flush=True)

    def radio_back_on(self):
        try:
            self.command('raw 0107010202')
        except (OSError, RuntimeError) as e:
            print('radio:', type(e).__name__, flush=True)
        return False

    def _nm_stamp(self, mode):
        _nm_need(mode in ('up', 'down', 'watch') and self.owns_bus_name and self.present)
        _nm_need(not self._internet_held() and getattr(self, 'sim_prev', None) == 'READY')
        _nm_need(not os.path.exists(SWITCH) and not os.path.exists(RADIO_OFF))
        _nm_need(self.session == (mode != 'down') and self.connected() == (mode == 'watch'))
        modem, sim = PROPS[MODEM][MM_MODEM], PROPS[SIM][MM_SIM]
        plane = getattr(self, 'data2', None)
        # A visible, observation-only second modem is expected. An actual
        # second data plane needs DDS ownership evidence outside this path.
        if self.sim2 is not None and self.sim2.objects:
            other = self.sim2.objects[MODEM2]
            if plane is None:
                _nm_need(not other[MM_MODEM]['PrimaryPort'].unpack() and not other[MM_MODEM]['Bearers'].unpack()
                         and MM_MODEM + '.Simple' not in other)
            else:
                # 1E: Modem/1 has its own NM device and may carry data. SIM1's link is
                # recoverable only while SIM2 holds no bearer (checked on both views).
                _nm_need(other[MM_MODEM]['PrimaryPort'].unpack() == NMDEV_PORTS[1]
                         and not other[MM_MODEM]['Bearers'].unpack() and not plane.connected())
        if plane is not None:
            # 1E: the DDS evidence: the module's settled lane is SIM1's.
            lane = self._data_lane()
            # A down observation may follow loss of the PDN. It cannot authorize activation.
            _nm_need(lane is not None and lane['lane'] == 0 and lane['want'] == 0)
            _nm_need(mode == 'down' or data_owner(lane) == 0)
            _nm_need(not plane.connected())
        _nm_need(modem['Sim'].unpack() == SIM and modem['SimSlots'].unpack() == [SIM]
                 and modem['PrimarySimSlot'].unpack() == 1
                 and modem['PrimaryPort'].unpack() == (IFACE if plane is None else NMDEV_PORTS[0])
                 and modem['DeviceIdentifier'].unpack() and modem['UnlockRequired'].unpack() == 1
                 and sim['Active'].unpack())
        if mode == 'watch':
            _nm_need(PROPS[BEARER][I + '.Bearer']['Interface'].unpack() == IFACE
                     and BEARER in modem['Bearers'].unpack())
        else:
            _nm_need(self.mms.context is None and self.mms.request is None)
        rows = _read_text(SIM_STATUS).splitlines(keepends=True)
        _nm_need(len(rows) in (1, 2) and (len(rows) == 1 or rows[1].startswith('SIM2 ')))
        card = _CARD_ROW.fullmatch(rows[0])
        _nm_need(card and card[1] == '1' and card[2] == 'READY'
                 and 0 < int(card[3]) < 2**32 and card[4] in ('READY', *_INIT_LABELS))
        status = {}
        for word in _read_text(STATE).split():
            key, _, value = word.partition('=')
            if key in ('t_first', 't_def', 't_act', 't_cfg', 't_up', 'stop', 'finished', 'error',
                       'blocked', 'pdn', 'registered', 'state'):
                _nm_need(key not in status)
                status[key] = int(value, 0)
        _nm_need(0 < status['t_first'] < 2**32 and (status['pdn'] == 5) == (mode != 'down'))
        _nm_need(all(status[k] == 0 for k in ('stop', 'finished', 'error', 'blocked')))
        if mode != 'down':
            _nm_need(status['registered'] > 0 and status['state'] in (2, 6)
                     and os.path.exists('/sys/class/net/' + IFACE + '/ifalias'))
        if mode == 'up':
            # Confirm a usable, unchanged alias at both ends of the NM read.
            # The address snapshot lives only during this one operation.
            status['addresses'] = session_addresses()
            _nm_need(any(status['addresses']))
        scope = (status['t_first'], int(card[3]), modem['DeviceIdentifier'].unpack(), getattr(self, '_nm_epoch', 0))
        return scope, self._data_publication_revision, status['state'] == 6, tuple(sorted(status.items()))

    def nm_gsm(self, mode, stamp):
        """Read a consistent target asynchronously. No profile order or global GSM state."""
        scope, revision, roaming, _ = stamp
        # Only NM or an explicit user action can initiate the first connection.
        # Until we have observed its active MM bearer, do not even query NM for recovery.
        bound = getattr(self, '_nm_bound', None)
        _nm_need(mode == 'watch' or bound is not None)
        owner = (yield _NM_OWNER).get_string()
        _nm_need(owner.startswith(':'))
        previous = None
        resumed = False
        if mode != 'watch':
            saved_scope, saved_revision, previous = bound
            _nm_need(scope == saved_scope and owner == previous.owner)
            released = getattr(self, '_nm_released', None)
            resumed = bool(released and released[0] == bound and _nm_clock() < released[1])
            _nm_need(revision == saved_revision + 1 or
                     resumed and getattr(self, '_nm_ack', None) == (bound, revision))
            if getattr(self, '_nm_sent', None) == bound:
                _nm_need(resumed)
        plane = getattr(self, 'data2', None)
        port = IFACE if plane is None else NMDEV_PORTS[0]
        first = yield from _nm_snapshot(owner, mode, previous, resumed, roaming, port, plane is not None)
        second = yield from _nm_snapshot(owner, mode, previous, resumed, roaming, port, plane is not None)
        _nm_need(first == second)
        link = first[0]
        # A profile may be edited while inspecting the device, or the device
        # may get a new active path while reading its profile. Recheck both.
        meta = yield _nm_values(owner, link.profile.path, _NM_SETTINGS)
        _nm_need(_nm_field(meta, 'VersionId', 't') == link.profile.version)
        dev = yield _nm_values(owner, link.device, _NM + '.Device')
        expected = 30 if link.active == '/' else 100
        _nm_need(_nm_field(dev, 'ActiveConnection', 'o') == link.active
                 and _nm_field(dev, 'Udi', 's') == MODEM and _nm_field(dev, 'Interface', 's') == port
                 and _nm_field(dev, 'State', 'u') == expected
                 and _nm_field(dev, 'StateReason', '(uu)') == (expected, first[4])
                 and _nm_paths(dev, 'AvailableConnections', 'Settings') == first[3])
        if not (_nm_field(dev, 'Autoconnect', 'b') and _nm_field(dev, 'Managed', 'b')):
            raise _NMRefused
        _nm_need(owner == (yield _NM_OWNER).get_string())
        _nm_need(stamp == self._nm_stamp(mode))
        return first[0]

    def _nm_run(self, mode):
        _nm_need(mode == 'watch' or getattr(self, '_nm_bound', None) is not None)
        stamp = self._nm_stamp(mode)
        link = yield from self.nm_gsm(mode, stamp)
        if mode == 'watch':
            self._nm_bound = stamp[0], stamp[1], link
            self._nm_released = None
            self._nm_tries = 0
            return
        if link.active == '/':
            # Spend this exact binding before sending. Errors, timeouts and
            # an unanswered request cannot grant another attempt next poll.
            self._nm_forget()
            yield link.owner, _NM_ROOT, _NM, 'ActivateConnection', V('(ooo)', (
                link.profile.path, link.device, '/')), '(o)'
        else:
            # One request only. Never chain a background up after a down.
            # A later normal poll must see the exact inactive device and
            # validate the binding, card and session again before activating.
            bound = self._nm_bound
            _nm_need(getattr(self, '_nm_sent', None) != bound)
            self._nm_sent, self._nm_ack = bound, None
            yield link.owner, _NM_ROOT, _NM, 'DeactivateConnection', V('(o)', (link.active,)), '()'
            if bound == self._nm_bound:
                self._nm_released = bound, _nm_clock() + 60
                if mode == 'up':
                    self.asked_at = time.monotonic() - 18

    def _nm_start(self, mode):
        if getattr(self, '_nm_busy', False):
            return
        self._nm_busy = True
        operation = self._nm_run(mode)
        epoch = getattr(self, '_nm_epoch', 0)
        stop = _nm_clock() + 2.0

        def advance(bus=None, result=None, *unused):
            try:
                reply = None
                if result is not None:
                    value = bus.call_finish(result)
                    if value.n_children():
                        reply = value.get_child_value(0)
                _nm_need(_nm_clock() < stop)
                owner, path, iface, method, args, reply_type = operation.send(reply)
                self.bus.call(owner, path, iface, method, args, GLib.VariantType.new(reply_type),
                              Gio.DBusCallFlags.NO_AUTO_START, 700, None, advance)
                return
            except (_NMRefused, GLib.Error):
                if epoch == getattr(self, '_nm_epoch', 0):
                    if mode == 'watch':
                        self._nm_tries = 0
                    else:
                        self._nm_forget()
                self._nm_busy = False
            except (StopIteration, _NMIncomplete, OSError, TypeError, ValueError, KeyError, IndexError):
                # No data or no owner is a normal outcome. No retries here,
                # profile edits, implicit device selection or diagnostic data.
                self._nm_busy = False
        advance()

    def _nm_forget(self):
        self._nm_epoch = getattr(self, '_nm_epoch', 0) + 1
        self._nm_seen = self._nm_bound = self._nm_released = self._nm_sent = self._nm_ack = None

    def _nm_note_close(self, sender, path, iface, method, args):
        # NM may finish our own DeactivateConnection through Simple.Disconnect
        # after the old bearer has already been withdrawn. Never infer that
        # acknowledgement just from an extra publication revision.
        sent = getattr(self, '_nm_sent', None)
        self._nm_ack = None
        if (sent and sent == self._nm_bound and sent[2].owner == sender and not self.connected()
                and path == MODEM and iface == I + '.Modem.Simple' and method == 'Disconnect'
                and args.unpack() == ('/',) and self._data_publication_revision == sent[1] + 1):
            self._nm_ack = sent, self._data_publication_revision + 1
        else:
            # An independent disconnect cancels recovery. A later neutral
            # device reason must not turn it into an automatic activation.
            self._nm_forget()

    def _nm_owner_changed(self, bus, sender, path, iface, signal, args):
        # A service may release the name and later reacquire it on the very
        # same connection. Never carry the previous binding across that gap.
        if (bus is self.bus and sender == _NM_DBUS and path == '/org/freedesktop/DBus'
                and iface == _NM_DBUS and signal == 'NameOwnerChanged'
                and args.get_type_string() == '(sss)'):
            name, old, new = args.unpack()
            if name == _NM and old and old != new:
                if getattr(self, 'data2', None) is not None:
                    self.data2.cancel_prepare()
                if isinstance(self.sim2, AutomaticSecond):
                    self.sim2.invalidate_settings()
                self._nm_forget()

    def _nm_watch_owner(self):
        if getattr(self, '_nm_watched_bus', None) is not self.bus:
            self._nm_forget()
            try:
                subscribed = self.bus.signal_subscribe(
                    _NM_DBUS, _NM_DBUS, 'NameOwnerChanged', '/org/freedesktop/DBus', _NM,
                    Gio.DBusSignalFlags.NONE, self._nm_owner_changed)
            except (GLib.Error, AttributeError):
                return False
            if not subscribed:
                return False
            self._nm_watched_bus = self.bus
        return True

    def _nm_remember(self):
        # Called from the existing poll. The first snapshot may precede NM's
        # ACTIVATED signal. At most three observations per public bearer.
        if not self._nm_watch_owner():
            return
        if getattr(self, '_nm_seen', None) != self._data_publication_revision:
            self._nm_seen = self._data_publication_revision
            self._nm_tries = 3
            self._nm_bound = self._nm_released = self._nm_sent = self._nm_ack = None
        if self._nm_tries and not getattr(self, '_nm_busy', False):
            self._nm_tries -= 1
            self._nm_start('watch')

    def nm_down(self):
        self._nm_start('down')

    def nm_up(self):
        self._nm_start('up')

    def name_acquired(self, bus, name):
        self._claiming = False
        self.owns_bus_name = True
        try:
            self.start_owned(bus)
            self.ims_poll()
        except Exception as error:
            self._exit_code = 1
            print('modem startup failed:', type(error).__name__, file=sys.stderr)
            self.loop.quit()

    def name_lost(self, bus, name):
        # A conflicting owner or a denied RequestName is terminal. A bus
        # outage is a service failure and may be handled by the supervisor.
        conflict = bus is not None and not bus.is_closed() and not self.owns_bus_name
        self._exit_code = 73 if conflict else 1
        self.owns_bus_name = False
        if getattr(self, 'data2', None) is not None:
            self.data2.cancel_prepare()
        print('MM name busy or denied' if conflict else 'MM bus lost', file=sys.stderr)
        self.loop.quit()

    def run(self):
        self._exit_code = 0
        self._claiming = True
        owner = Gio.bus_own_name(Gio.BusType.SYSTEM, I, Gio.BusNameOwnerFlags.DO_NOT_QUEUE,
                                 self.acquired, self.name_acquired, self.name_lost)
        GLib.unix_signal_add(GLib.PRIORITY_HIGH, signal.SIGTERM, self.loop.quit)
        try:
            self.loop.run()
        finally:
            if self.radio_events is not None:
                self.radio_events.stop()
            self.ims_shutdown()
            Gio.bus_unown_name(owner)
        return self._exit_code


if __name__ == '__main__':
    sys.exit(Modemd().run())
