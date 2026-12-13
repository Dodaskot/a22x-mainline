#!/usr/bin/env python3
"""A22x modem service: presents the modem to the desktop through the ModemManager D-Bus API.

Phosh enables its "Cellular" tile when a modem object exists; NetworkManager turns the tile's switch into
Modem.Enable(). The state comes from the kernel module (debugfs a22x_sms/state). Nothing identifying is published:
the IMEI, IMSI, ICCID and phone number properties stay empty.
"""
import base64
from binascii import unhexlify
import glob
import ipaddress
import stat
from hashlib import sha256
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
INBOX, READ = Path('/var/lib/a22x-sms/inbox'), Path('/var/lib/a22x-sms/read')
SMS_PART_WAIT = 1800    # s: a long message whose missing parts do not come is shown without them (marked) after this
VOICE = '/usr/local/lib/a22x-modem/a22x-voice'
VOICE_TONE = '/run/a22x-voice-tone'     # "ringback": a22x-voice plays the local ringing tone (older versions ignore it)
BT_STATUS = '/run/a22x-voice-bt-status'
VOICE_CTL = '/run/a22x-voice-ctl'       # the call's output and microphone for a22x-voice ("route=…", "mute=…")
CA = 'org.a22x.CallAudio'               # speaker and microphone of a call, for the user's a22x-callaudio
# Older MM providers automatically reject a second call on both CS and IMS.
CS_PROVIDER = Path('/usr/lib/aarch64-linux-gnu/calls/plugins/provider/mm/libmm.so')
CS_PROVIDER_SHA256 = '666ab5c7db1b097527b5f645b61a81f4df112e3b2f447362e05c6f42c3f882c4'
CS_PROVIDER_D9_SHA256 = 'c4cc11d40b619900e54ed272d116c9cc4a55a17034ee3bb239c8679423b03ad1'
CS_PROVIDER_D16_SHA256 = '49b4507a51e7b46e724710c34a68769a62c5b2ebd1bf5867cea2a213fc3a16a0'
IMS_SERVICE = '/usr/local/lib/a22x-volte/a22x_ims.py'
IMS_QUIT_GRACE, IMS_TERM_GRACE = 65, 12   # seconds for deregistration and final shutdown
VOLTE_CALL = '/usr/local/lib/a22x-volte/volte_call.py'    # recovery of an abandoned IMS registration
VOLTE_SWITCH = '/etc/a22x/volte'                          # "on": dialled calls go over VoLTE first
VOLTE_MARK = '/var/lib/a22x-modem/volte-registered'       # an IMS registration is (or was left) in place
# volte_call.py registers for 7200 s (Expires) and renews the mark then: a registration left by a broken call is gone in
# the network after that, with some margin. Attempts to take it off sooner back off from 1 to 30 minutes.
VOLTE_REG_LIFE, VOLTE_CLEAN_FIRST, VOLTE_CLEAN_MAX = 7200 + 600, 60, 1800
VOLTE_UP = '/usr/local/lib/a22x-volte/ims-up.sh'          # gives the IMS interface its address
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
SWITCH = '/run/a22x-data-off'          # exists: the user switched mobile data off
FIREWALL = '/usr/local/lib/a22x-modem/firewall.sh'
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
        'SupportedIpFamilies': V('u', 2),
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
             'Timestamp': V('s', ''), 'DischargeTimestamp': V('s', ''), 'DeliveryState': V('u', 0), 'Storage': V('u', 2)}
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


def session_addresses(alias=None):
    """The internet session's addresses from the module's interface alias: the global IPv6 address (None when the
    session has no IPv6) and the IPv4 part {'address', 'dns'} (None without IPv4, n059+)."""
    try:
        words = (_read_text('/sys/class/net/%s/ifalias' % IFACE) if alias is None else alias).split()
    except OSError:
        return None, None
    v6 = words[1] if len(words) >= 2 and words[1] not in ('::', '') else None
    kv = dict(w.split('=', 1) for w in words[2:] if '=' in w)
    v4 = None
    if kv.get('v4', '0.0.0.0') != '0.0.0.0':
        v4 = {'address': kv['v4'], 'dns': [d for d in kv.get('dns4', '').split(',') if d and d != '0.0.0.0']}
    return v6, v4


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

    def publish(self, objects):
        registrations = []
        try:
            for path in (SIM2, MODEM2):
                for interface, props in objects[path].items():
                    xml = ''.join('<property name="%s" type="%s" access="read"/>' %
                                  (name, value.get_type_string()) for name, value in props.items())
                    if interface == MM_MODEM:
                        xml += '<signal name="StateChanged"><arg type="i"/><arg type="i"/><arg type="u"/></signal>'
                    handle = self.bus.register_object(path, info(interface, xml), self.reject, self.get, None)
                    if not handle:
                        raise RuntimeError('Cannot export observation')
                    registrations.append(handle)
        except Exception:
            for handle in reversed(registrations):
                self.bus.unregister_object(handle)
            raise
        self.objects, self.ids = objects, registrations
        self.bus.emit_signal(None, ROOT, DBUS_OM, 'InterfacesAdded', V('(oa{sa{sv}})', (MODEM2, objects[MODEM2])))

    def revise(self, objects):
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

    def update_evidence(self, bus, startup, first, last):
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
            last = self.read(startup) if first is not None else None
            self.update_evidence(bus, startup, first, last)
        except (GLib.Error, OSError, RuntimeError, ValueError):
            try:
                self.interrupt()
            except (GLib.Error, OSError, RuntimeError):
                pass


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


class Modemd:
    def __init__(self):
        self.bus = None
        self.radio_events = None
        self.owns_bus_name = False
        source2 = os.environ.get('A22X_SIM2_READONLY')
        self.sim2 = ReadOnlySlot2(source2) if source2 in ('card', 'v1') else None
        if source2 == 'v2':
            self.sim2 = ReadOnlySlot2V2()
        self.ids = []                 # registered modem and SIM objects
        self.present = False
        self.loop = GLib.MainLoop()
        self.calls, self.sms, self.objects, self.n = {}, {}, {}, 0    # call and message objects by path
        self.call_seq = None
        self.announced = set()
        self.cs_query = self.cs_action = self.cs_floor = None
        self.cs_recheck = False
        self.cs_closing = {}
        self.cs_enabled = os.environ.get('A22X_CS_MULTI') == '1' and self.cs_provider_ready()
        # The provider reads this once while constructing its origin. Never
        # upgrade an unverified single-call instance when the file appears.
        self.ims_multi_enabled = os.environ.get('A22X_IMS_MULTI') == '1' and self.cs_provider_ready()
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
        self.centre, self.outbox, self.ref = None, [], 0
        # Airplane mode (GNOME) blocks Wi-Fi and Bluetooth and switches the cellular modem off together; the cellular
        # tile only does the latter. Both moments are kept: airplane mode when they lie within a few seconds.
        self.blocked, self.blocked_at, self.off_at = airplane(), -100.0, 0.0
        self.modes_done = False
        self.session, self.asked_at = False, 0.0
        self.apn_written, self.apn_at = None, -1e9      # the last line given to the module's apn file, and when
        self.home, self.imsi_seq, self.imsi_at = None, None, -1e9    # the SIM's home network, from its IMSI (D5)
        self.imsi_received = False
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
        self.bus = bus
        self.export(ROOT, I, XML[I])
        self.export(ROOT, CA, XML[CA])
        bus.register_object(ROOT, info('org.freedesktop.DBus.ObjectManager', OM), self.call, None, None)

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
        return PROPS[path][iface][name]

    def managed(self):
        visible = {MODEM: PROPS[MODEM]} if self.present else {}
        if self.sim2 is not None and self.sim2.objects:
            visible[MODEM2] = self.sim2.objects[MODEM2]
        return visible

    def call(self, bus, sender, path, iface, method, args, inv):
        try:
            if path in (MODEM2, SIM2):
                return ReadOnlySlot2.reject(bus, sender, path, iface, method, args, inv)
            if self.sim2 is not None and path == MODEM and method in ('Disconnect', 'DeleteBearer'):
                target = args.unpack()[0]
                # Only a published MMS bearer belongs to the dedicated bridge.
                if target not in (BEARER, '/') and (target != self.mms.path or self.mms.context is None):
                    inv.return_dbus_error(I + '.Error.Core.InvalidArgs', 'Unknown bearer')
                    return
            if iface == CA:
                inv.return_value(V('(b)', (self.call_audio(method, args.unpack()[0]),)))
            elif iface == I + '.Sim':
                self.sim_call(method, args.unpack(), inv)
            elif iface in (I + '.Modem.Voice', I + '.Call'):
                inv.return_value(self.voice_call(path, iface, method, args.unpack()))
            elif iface == I + '.Modem.Modem3gpp.Ussd':
                self.ussd_call(method, args.unpack(), inv)
            elif iface in (I + '.Modem.Messaging', I + '.Sms'):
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
                m = PROPS[MODEM][I + '.Modem']
                inv.return_value(V('(a{sv})', ({'state': m['State'], 'signal-quality': m['SignalQuality'],
                                                'access-technologies': m['AccessTechnologies']},)))
            elif method in ('Connect', 'CreateBearer') and iface != I + '.Bearer':
                if method == 'Connect':
                    self.connect()
                inv.return_value(V('(o)', (BEARER,)))
            elif method == 'Connect':
                self.connect()
                inv.return_value(None)
            elif method in ('Disconnect', 'DeleteBearer'):
                self.disconnect()
                inv.return_value(None)
            elif method == 'SetCurrentModes':
                self.set_modes(args.unpack()[0][0])
                inv.return_value(None)
            elif method in ('ScanDevices', 'SetLogging', 'SetPowerState'):
                inv.return_value(None)
            else:
                inv.return_dbus_error(I + '.Error.Core.Unsupported', 'Not supported on this modem yet')
        except Exception as e:
            print('D-Bus request failed:', type(e).__name__, flush=True)
            inv.return_dbus_error(I + '.Error.Core.Failed', 'Modem request failed')

    def emit(self, path, iface, signal, args):
        self.bus.emit_signal(None, path, iface, signal, args)

    def update(self, path, iface, **new):
        cur, changed = PROPS[path][iface], {}
        for k, v in new.items():
            if not cur[k].equal(v):
                cur[k] = changed[k] = v
        if changed and self.present:
            self.emit(path, 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
                      V('(sa{sv}as)', (iface, changed, [])))
        return changed

    def set_present(self, on):
        if not on:
            self.mms.reset()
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
            self.ids = [self.export(SIM, I + '.Sim', XML[I + '.Sim']), self.export(BEARER, I + '.Bearer', XML[I + '.Bearer'])]
            self.ids += [self.export(MODEM, i, XML[i]) for i in PROPS[MODEM]]
            self.present = True
            for p in (MODEM,):
                self.emit(ROOT, 'org.freedesktop.DBus.ObjectManager', 'InterfacesAdded', V('(oa{sa{sv}})', (p, PROPS[p])))
        else:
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
                        self.volte_hangup()
                    self.call_state(p, self.TERMINATED, 6)
            self.audio()
            self.present = False
            for p in (MODEM,):
                self.emit(ROOT, 'org.freedesktop.DBus.ObjectManager', 'InterfacesRemoved', V('(oas)', (p, list(PROPS[p]))))
            for i in self.ids:
                self.bus.unregister_object(i)
            self.ids = []
        print('modem', 'present' if on else 'gone', flush=True)

    # -- data session: the module opens it by itself, "connect" hands its addresses to NetworkManager
    def connected(self):
        return PROPS[BEARER][I + '.Bearer']['Connected'].unpack()

    def connect(self):
        if subprocess.run(['sh', FIREWALL], check=False).returncode:
            raise RuntimeError('the firewall could not be set up')
        if not self.session:
            raise RuntimeError('the data session is not open yet')
        v6, v4 = session_addresses()
        if not v6 and not v4:
            raise RuntimeError('the data session is not open yet')
        self.bearer_addresses = (v6, v4)
        subprocess.run(['ip', 'link', 'set', 'dev', IFACE, 'addrgenmode', 'none'], check=False)
        none = V('a{sv}', {'method': V('u', 0)})
        # DNS64 only for a session without IPv4: with IPv4 (dual stack) its made-up NAT64 addresses would lead nowhere,
        # the operator's DNS (dns4) answers instead
        dns6 = {} if v4 else {'dns%d' % i: V('s', resolver) for i, resolver in enumerate(dns64_resolvers(), 1)}
        self.update(BEARER, I + '.Bearer', Interface=V('s', IFACE), Ip6Config=V('a{sv}', dict({
            'method': V('u', 2), 'address': V('s', v6), 'prefix': V('u', 64), 'gateway': V('s', 'fe80::1'),
            'mtu': V('u', 1400)}, **dns6)) if v6 else none,
            Ip4Config=V('a{sv}', dict({'method': V('u', 2), 'address': V('s', v4['address']), 'prefix': V('u', 32),
                                       'mtu': V('u', 1400)}, **{'dns%d' % (k + 1): V('s', d) for k, d in enumerate(v4['dns'])}))
            if v4 else none)
        self.update(BEARER, I + '.Bearer', Connected=V('b', True))
        self.update(MODEM, I + '.Modem', Bearers=V('ao', self.mms.paths()))
        print('data session handed over', flush=True)
        self.poll()

    def disconnect(self, poll=True):
        self.mms.reset()
        self.update(BEARER, I + '.Bearer', Connected=V('b', False))
        self.update(MODEM, I + '.Modem', Bearers=V('ao', []))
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

    # -- calls
    RINGING_OUT, RINGING_IN, ACTIVE, HELD, WAITING, TERMINATED = 2, 3, 4, 5, 6, 7

    def command(self, text):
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
        if (proc is not None and self.ims_multi_enabled and
                os.environ.get('A22X_IMS_MULTI') == '1' and self.cs_provider_ready()):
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
                path = self.call_add(1, number)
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

    def call_add(self, direction, number=''):
        if not self.call_current():
            # Old delayed probes and releases must not cross into a new call.
            self.cs_action = self.cs_query = None
            self.cs_recheck = False
            self.cs_closing.clear()
        path = self.add('Call', dict(CALL_PROPS, Direction=V('i', direction), Number=V('s', number)))
        self.calls[path] = None             # the modem's call number, once known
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

    @staticmethod
    def cs_provider_ready():
        try:
            return (CS_PROVIDER.is_file() and not CS_PROVIDER.is_symlink() and
                    sha256(CS_PROVIDER.read_bytes()).hexdigest() in (
                        CS_PROVIDER_SHA256, CS_PROVIDER_D9_SHA256, CS_PROVIDER_D16_SHA256))
        except OSError:
            return False

    def cs_admit(self):
        # If the provider is removed during service, do not admit another waiting call.
        return self.cs_enabled and self.cs_provider_ready()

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
                or not self.cs_enabled or (code not in (1, 3) and not self.cs_provider_ready())):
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

    def hangup_call(self, path, tolerate_modem_error=False, *, method='internal'):
        if path not in self.calls:
            return
        state = PROPS[path][I + '.Call']['State'].unpack()
        print('call end D-Bus', method, 'state', state, 'ims_path', path == self.volte_path,
              'mono_ms', time.monotonic_ns() // 1000000, flush=True)
        if state == self.TERMINATED:
            if path == self.volte_path:
                self.volte_path = None
            return
        if self.multi_key(path):
            self.multi_control('drop', path)
            return
        if path == self.volte_path:
            self.volte_path = None
            self.volte_hangup()
        elif len(self.call_live()) > 1:
            if state == self.WAITING:
                self.manage(1)
            else:
                self.manage(3, path)
            return   # a failed release must not delete an ongoing call
        elif state != 0:
            try:
                self.command('hangup')
            except (OSError, RuntimeError):
                if not tolerate_modem_error:
                    raise
        self.call_state(path, self.TERMINATED, 4)

    def voice_call(self, path, iface, method, args):
        if iface == I + '.Call':
            state = PROPS[path][iface]['State'].unpack()
            if method == 'Start':
                if state != 0 or self.call_current() != path or self.ims_owns_voice():
                    raise RuntimeError('call already started')
                if not self.volte_start(path):
                    self.command('dial ' + PROPS[path][iface]['Number'].unpack())
                self.call_state(path, 1, 1)
            elif method == 'Accept':
                if self.multi_key(path):
                    self.multi_control('accept', path)
                elif path == self.volte_path:
                    if state != self.RINGING_IN or not self.ims_send('answer'):
                        raise RuntimeError('IMS call cannot be answered')
                    self.call_state(path, self.ACTIVE, 3)
                elif state == self.WAITING:
                    self.manage(4)
                elif state == self.RINGING_IN and not self.ims_owns_voice() and self.call_live() == [path]:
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
        if method in ('HoldAndAccept', 'HangupAndAccept') and self.multi_paths:
            target = self.multi_target(self.WAITING, self.HELD)
            if not target:
                raise RuntimeError('no additional IMS call')
            self.multi_control('accept' if method == 'HoldAndAccept' else 'replace', target)
            return None
        if method == 'ListCalls':
            return V('(ao)', (list(self.calls),))
        if method == 'CreateCall':
            number = ''.join(c for c in args[0].get('number', '') if c in '+*#0123456789')
            if not number:
                raise RuntimeError('no number')
            if self.call_current() or self.ims_owns_voice():
                raise RuntimeError('there is a call already')
            path = self.call_add(2, number)
            self.announce(path)
            return V('(o)', (path,))
        if method == 'DeleteCall':
            target = args[0]
            if target in self.calls:
                self.hangup_call(target, tolerate_modem_error=True, method=method)
                if not self.multi_key(target) and self.call_value(target) != self.TERMINATED:
                    # DeleteCall must not tear down the D-Bus object on an unconfirmed release.
                    return None
                if getattr(self, 'ringing', None) == target:
                    self.ringing = None
                self.announced.discard(target)
                del self.calls[target]
                if self.multi_key(target):
                    self.multi_sync()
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
            elif self.volte_path:
                self.volte_path = None
                self.volte_hangup()
            elif not self.cs_enabled and not self.multi_live and not self.ims_pending_end:
                # Preserve the legacy idle recovery command only outside managed sessions.
                self.command('hangup')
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
    def ims_enabled(self):
        try:
            return (getattr(self, 'sim_prev', None) == 'READY' and not os.path.exists(RADIO_OFF)
                    and Path(VOLTE_SWITCH).read_text().strip() == 'on')
        except OSError:
            return False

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
        if not self.ims_enabled():
            self.ims_stop()
            return
        if self.ims_proc is not None or (self.volte and self.volte.poll() is None):
            return
        if self.volte_up is not None or self.volte_retry_at:
            return  # Wait for the interface helper before starting a new owner.
        if time.monotonic() < self.ims_retry_at:
            return
        try:
            proc = subprocess.Popen([sys.executable, IMS_SERVICE], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                    stderr=subprocess.DEVNULL, text=True, bufsize=1)
        except OSError as e:
            self.ims_back_off()
            print('could not start IMS service:', type(e).__name__, flush=True)
            return
        self.ims_proc, self.ims_started = proc, time.monotonic()
        self.ims_stop_at = None
        self.ims_registered = self.ims_stopping = self.ims_pending_end = False
        self.ims_buffer.clear()
        self.multi_bind(proc)
        os.set_blocking(proc.stdout.fileno(), False)
        GLib.io_add_watch(proc.stdout, GLib.PRIORITY_DEFAULT, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR,
                          self.ims_line, proc)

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
        self.ims_pending_end = True
        self.ims_send('hangup')

    def volte_fallback(self, path):
        # The worker may reply after the SIM, radio or modem was removed.
        if not self.present or not self.ims_enabled():
            self.call_state(path, self.TERMINATED, 6)
            return
        print('VoLTE unavailable, dialling over CS', flush=True)
        self.audio()
        try:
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
        try:
            helper = Path(__file__).with_name('a22x-notify.py')
            subprocess.Popen([sys.executable, '-I', str(helper), 'cell-broadcast', title, text],
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        except OSError as e:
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
        if self.ussi_id is not None:
            self.ims_send('ussi cancel %s %s' % (self.ussi_cookie, self.ussi_id))
            self.ussi_end(error=error)

    def ussi_tick(self):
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
        if token != self.ussi_id:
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
        self.ussd_inv, self.ussd_at = inv, time.monotonic()
        self.ussi_id, self.ussi_until = token, deadline
        self._radio_deadline()
        self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 2),
                    NetworkRequest=V('s', ''), NetworkNotification=V('s', ''))
        if not self.ims_send('ussi %s %s %s %d %s' % (action, self.ussi_cookie, token, deadline, payload)):
            self.ussi_end(error='IMS control unavailable')

    def ussd_call(self, method, args, inv):
        self.ussi_tick()
        props = PROPS[MODEM][I + '.Modem.Modem3gpp.Ussd']
        state = props['State'].unpack()
        try:
            if method == 'Cancel':
                if self.ussi_id:
                    self.ussi_cancel('cancelled')
                    inv.return_value(None)
                    return
                if state == 1 and not self.ussd_inv:
                    inv.return_value(None)
                    return
                self.command('raw 0c0801' + ussd_frame(3).hex())
                self.ussd_done(error='cancelled')
                self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 1), NetworkRequest=V('s', ''))
                inv.return_value(None)
                return
            if (getattr(self, 'sim_prev', 'READY') != 'READY' or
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
            if self.ussi_id or (method == 'Initiate' and self.ussi_selected):
                self.ussi_request(method, args[0], inv)
                return
            frame = ussd_frame(1 if method == 'Initiate' else 2, args[0])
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
        if method == 'Initiate' and self.ussi_available():
            now = self.ussi_now()
            self.ussi_probe = dict(sent=now, end=now + USSD_WAIT * 1000, generation=self.ussi_cookie,
                                   next=self.sec_seq + 1, mono=self.ussi_modem_clock())
        try:
            self.command('raw 0c0801' + frame.hex())
        except (OSError, RuntimeError):
            self.ussi_probe = None
            inv.return_dbus_error(I + '.Error.Core.Failed', 'The modem did not take the USSD command')
            return
        self.ussd_inv, self.ussd_at = inv, time.monotonic()
        self._radio_deadline()
        self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 2))
        print('USSD', 'request' if method == 'Initiate' else 'answer', 'sent', flush=True)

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
            self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 1))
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
            if r[2] != 'ipc0':
                continue
            if getattr(self, 'sim_prev', 'READY') != 'READY':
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
                self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 3 if need else 1),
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
                    self.update(MODEM, I + '.Modem.Modem3gpp.Ussd', State=V('u', 1))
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
        for seq, _, b in rows:
            if seq > self.call_seq:
                self.call_seq = seq
                try:
                    self.modem_message(b[0] << 8 | b[1], b[2], b[3:])
                except Exception as e:
                    print('modem message failed:', type(e).__name__, flush=True)
        return True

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
            if d[0] == 4 and d[1] == 1 and code != 0x8000 and self.outbox:
                self.sent(False)
        elif cmd == 0x040a and len(d) >= 12:
            self.centre = d[:d[0] + 1]
            self.send_next()
        elif cmd == 0x0401 and len(d) >= 4 and self.outbox:
            self.sent(d[1] | d[2] << 8 == 0, d[3])

    def announce(self, path):
        if path in self.calls and path not in self.announced and self.call_value(path) != self.TERMINATED:
            self.announced.add(path)
            print('call announced to the desktop', flush=True)
            self.emit(MODEM, I + '.Modem.Voice', 'CallAdded', V('(o)', (path,)))
        return False

    # -- messages
    def sms_list(self):
        self.update(MODEM, I + '.Modem.Messaging', Messages=V('ao', list(self.sms)))

    def sms_poll(self):
        """Every stored message becomes an object; long ones when all their parts are there."""
        self.mms.check()
        pushes = []
        known = {f for x in self.sms.values() for f in x.get('files', ())}
        parts = {}
        pending = INBOX.glob('*.hex') if INBOX.is_dir() else ()
        if known:
            pending = (f for f in pending if f not in known)
        for f in sorted(pending, key=lambda x: x.stat().st_mtime):
            try:
                raw = bytes.fromhex(f.read_text().strip())
                m = a22x_sms.decode(raw)
                if m['kind'] == 'SMS' and self.mms.collect(pushes, f, m, raw):
                    continue
            except Exception:
                continue
            if m['kind'] != 'SMS':
                continue
            if m['group']:
                # A binary push may reuse a text SMS reference while MMS is inactive.
                key = (m['sender'], *m['group'][:2], m['part_format'])
                parts.setdefault(key, {})[m['group'][2]] = (f, m)
            else:
                self.sms_received([f], m, m['text'])
        self.mms.deliver(pushes)
        for key, got in parts.items():
            if len(got) >= key[2]:
                order = [got[k] for k in sorted(got)]
                self.sms_received([f for f, m in order], order[0][1], ''.join(m['text'] for f, m in order))
            elif time.time() - max(f.stat().st_mtime for f, m in got.values()) > SMS_PART_WAIT:
                # parts that never came (lost, or the sender gave up): what came is shown, the gaps marked
                text = ''.join(got[k][1]['text'] if k in got else ' […] ' for k in range(1, max(got) + 1))
                text += ' […]' if max(got) < key[2] else ''
                print('long message shown without %d of its %d parts' % (key[2] - len(got), key[2]), flush=True)
                order = [got[k] for k in sorted(got)]
                self.sms_received([f for f, m in order], order[0][1], text)
        return True

    def sms_received(self, files, m, text, *, data=None):
        # Use the service centre's own time zone when present, including UTC.
        tz = m.get('tz')
        zone = time.strftime('%z')[:3] if tz is None else '%s%02d:%02d' % ('-' if tz < 0 else '+', abs(tz) // 60, abs(tz) % 60)
        when = m['time'].replace(' ', 'T') + zone if m['time'] else ''
        props = dict(SMS_PROPS, Number=V('s', m['sender']), Text=V('s', text), Timestamp=V('s', when))
        if data is not None:
            props['Data'] = V('ay', data)
        path = self.add('Sms', props)
        self.sms[path] = {'files': files}
        if data is not None:
            self.sms[path]['mms'] = True
        self.sms_list()
        self.emit(MODEM, I + '.Modem.Messaging', 'Added', V('(ob)', (path, True)))

    def message_call(self, path, iface, method, args):
        if iface == I + '.Sms':
            if method == 'Send':
                if self.sms.get(path, {}).get('mms'):
                    raise RuntimeError('Cannot send a received WAP Push as SMS')
                p = PROPS[path][iface]
                self.ref = (self.ref + 1) & 255
                units = a22x_sms.encode(p['Number'].unpack(), p['Text'].unpack(), self.ref)
                self.update(path, iface, State=V('u', 4))
                self.outbox += [(path, u, k == len(units) - 1) for k, u in enumerate(units)]
                if len(self.outbox) == len(units):
                    self.send_next()
            return None
        if method == 'List':
            return V('(ao)', (list(self.sms),))
        if method == 'Create':
            number = ''.join(c for c in args[0].get('number', '') if c in '+0123456789')
            path = self.add('Sms', dict(SMS_PROPS, State=V('u', 0), PduType=V('u', 2), Number=V('s', number),
                                        Text=V('s', args[0].get('text', ''))))
            self.sms[path] = {}
            self.sms_list()
            return V('(o)', (path,))
        if method == 'Delete':
            x = self.sms.pop(args[0], None)
            if x is not None:
                READ.mkdir(mode=0o700, exist_ok=True)
                for f in x.get('files', ()):        # the messages program has it now; the original stays on the phone
                    f.rename(READ / f.name)
                self.mms.forget(x.get('files', ()))
                self.sms_list()
                self.emit(MODEM, I + '.Modem.Messaging', 'Deleted', V('(o)', (args[0],)))
                self.remove(args[0])
            return None
        raise RuntimeError('not supported yet')

    def send_next(self):
        if not self.outbox:
            return
        if not self.centre:
            self.command('raw 040a02')      # the service centre is on the SIM; the answer continues here
            return
        path, unit, last = self.outbox[0]
        body = self.centre + unit
        self.command('raw 040101' + (bytes([2, 2 if last else 1, 2, len(body)]) + body).hex())

    def sent(self, ok, ref=0):
        path, unit, last = self.outbox.pop(0)
        if not ok:
            self.outbox = [x for x in self.outbox if x[0] != path]
        if path in self.sms and (last or not ok):
            self.update(path, I + '.Sms', State=V('u', 5 if ok else 3), MessageReference=V('u', ref))
        print('message', 'sent' if ok else 'not sent', flush=True)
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
        print('radio', 'off (airplane mode)' if want else 'on', flush=True)

    def enable(self, on):
        """The tile's switch: off takes the mobile interface down, the modem stays registered."""
        if on == (not os.path.exists(SWITCH)):
            return
        if on:
            os.unlink(SWITCH)
        else:
            open(SWITCH, 'w').close()
            self.off_at = time.monotonic()
            self.disconnect()
        print('mobile data', 'on' if on else 'off', flush=True)
        self.radio()
        self.poll()

    def poll(self):
        if self.radio_events is not None:
            self.radio_events.check()
        self.bluetooth_poll()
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
        state = DISABLED if os.path.exists(SWITCH) else CONNECTED if reg and up else REGISTERED if reg else SEARCHING
        if lock != 1:
            # the SIM asks for its PIN (or PUK): the modem is shown, locked, so that the desktop asks for the code
            state = LOCKED
            self.update(MODEM, I + '.Modem', State=V('i', state))
            self.set_present(True)
        old = PROPS[MODEM][I + '.Modem']['State'].unpack()
        if os.path.exists(SWITCH) and self.connected():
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
        session = s.get('pdn') == 5 and os.path.exists('/sys/class/net/%s/ifalias' % IFACE)
        self.session = session
        self.volte_iface()
        if self.owns_bus_name:
            self.ims_poll()
            self.volte_cleanup()
        if session and self.connected() and session_addresses() != getattr(self, 'bearer_addresses', None):
            # the session was opened again with other addresses (another access point, a reopen between two looks):
            # the bearer goes down, and NetworkManager is asked to connect again with the new ones
            print('the data session has other addresses now', flush=True)
            self.disconnect(poll=False)
            self.asked_at = time.monotonic() - 16        # NetworkManager is asked again in some 4 s
        if session:
            self.set_present(True)
            if not self.connected() and not os.path.exists(SWITCH) and time.monotonic() - self.asked_at > 20:
                self.asked_at = time.monotonic()
                self.nm_up()
        elif self.connected():
            self.disconnect(poll=False)
            self.nm_down()      # NetworkManager does not always follow the bearer: its addresses are gone
        if self.sim2 is not None:
            self.sim2.poll(self.bus, s)
        return True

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
        if prev == 'READY' and state != 'READY':
            # A subsequent READY may belong to another SIM.
            if CB_PROFILE_MODE == 'local-v1':
                self._cb_after = time.clock_gettime_ns(time.CLOCK_BOOTTIME)
            self.volte_can_fallback = False
            self.ussi_reset()
        if prev in absent and state and state not in absent and not os.path.exists(RADIO_OFF):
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
            self.update(SIM, I + '.Sim', Imsi=V('s', ''), OperatorIdentifier=V('s', ''), OperatorName=V('s', ''))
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

    def apn_sync(self):
        """Gives the configured access point to the module when its own differs; an open session is then closed and
        opened again with it (n059+; older modules have no apn file)."""
        want = apn_wanted(self.home)
        if not want:
            return
        try:
            cur = dict(w.split('=', 1) for w in _read_text(APN_CTL).split() if '=' in w)
        except OSError:
            return
        t, apn, user, pw = want
        same = (int(cur.get('type', '0'), 16) == t and cur.get('apn') == apn and int(cur.get('user_len', -1)) == len(user)
                and int(cur.get('pass_len', -1)) == len(pw))
        if same or cur.get('pending') == '1':
            return
        name = {v: k for k, v in APN_TYPES.items()}[t]
        line = '%s %s %s %s%s' % (name, apn, user or '-', pw or '-', ' reopen' if self.session else '')
        if line == self.apn_written and time.monotonic() - self.apn_at < 60:
            return                          # the same again at most once a minute (also when the module refused it)
        self.apn_written, self.apn_at = line, time.monotonic()
        try:
            with open(APN_CTL, 'w') as f:
                f.write(line)
            print('access point given to the module:', name, '(reopen)' if self.session else '', flush=True)
        except OSError as e:
            print('access point:', type(e).__name__, flush=True)

    def radio_back_on(self):
        try:
            self.command('raw 0107010202')
        except (OSError, RuntimeError) as e:
            print('radio:', type(e).__name__, flush=True)
        return False

    @staticmethod
    def nm_gsm():
        """The mobile connection's UUID and whether NetworkManager has it active (on a device)."""
        out = subprocess.run(['nmcli', '-t', '-f', 'UUID,TYPE,DEVICE', 'connection', 'show'], capture_output=True,
                             text=True, timeout=5).stdout
        uuid = next((l.split(':')[0] for l in out.splitlines() if ':gsm:' in l), None)
        return uuid, bool(uuid and [l for l in out.splitlines() if l.startswith(uuid) and l.split(':')[2]])

    def nm_down(self):
        """NetworkManager: take the mobile connection down (in the background)."""
        try:
            uuid, active = self.nm_gsm()
            if active:
                subprocess.Popen(['nmcli', 'connection', 'down', uuid], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                print('asked NetworkManager to disconnect', flush=True)
        except (OSError, subprocess.SubprocessError) as e:
            print('nmcli:', type(e).__name__, file=sys.stderr)

    def nm_up(self):
        """NetworkManager: bring the mobile connection up (in the background). Still active although the bearer is
        down (it kept the old session's addresses): down first, then up."""
        try:
            uuid, active = self.nm_gsm()
            if not uuid:
                return
            if active:
                dev = subprocess.run(['nmcli', '-t', '-f', 'TYPE,STATE', 'device'], capture_output=True, text=True,
                                     timeout=5).stdout
                if 'gsm:connected' not in dev.splitlines():
                    return                  # still activating (or going down): leave it
                subprocess.Popen(['sh', '-c', 'nmcli connection down "$0"; nmcli connection up "$0"', uuid],
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                print('asked NetworkManager to connect again (it kept the old addresses)', flush=True)
                return
            subprocess.Popen(['nmcli', 'connection', 'up', uuid], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            print('asked NetworkManager to connect', flush=True)
        except (OSError, subprocess.SubprocessError) as e:
            print('nmcli:', type(e).__name__, file=sys.stderr)

    def name_acquired(self, bus, name):
        self.owns_bus_name = True
        self.ims_poll()

    def run(self):
        Gio.bus_own_name(Gio.BusType.SYSTEM, I, Gio.BusNameOwnerFlags.NONE, self.acquired, self.name_acquired,
                         lambda *a: (print('the name is taken or not allowed', file=sys.stderr), self.loop.quit()))
        GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGTERM, self.loop.quit)
        try:
            self.loop.run()
        finally:
            if self.radio_events is not None:
                self.radio_events.stop()
            self.ims_shutdown()


if __name__ == '__main__':
    Modemd().run()
