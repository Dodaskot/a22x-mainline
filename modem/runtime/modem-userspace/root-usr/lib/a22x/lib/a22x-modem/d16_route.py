"""Exclusive PCM 2 ownership for a22x-voice.

Stage an unprivileged graph before touching mixer state. Mute both modem
directions before switching and retain mute if cleanup cannot confirm a
single owner. Only a new explicit request may select Bluetooth after loss.
"""
import os
from pathlib import Path
import pwd
import re
import select
import stat
import subprocess as sp
import sys
import time

CONTROLS = ('PCM_2_PB_CH1 DL2_CH1', 'PCM_2_PB_CH2 DL2_CH2',
            'UL2_CH1 PCM_2_CAP_CH1', 'UL2_CH2 PCM_2_CAP_CH1')
DIRECT = {'PCM_2_PB_CH1 ADDA_UL_CH1', 'PCM_2_PB_CH2 ADDA_UL_CH2',
          'ADDA_DL_CH1 PCM_2_CAP_CH1', 'ADDA_DL_CH2 PCM_2_CAP_CH1'}
PCM_CARD = 'mt6833mt6359'
HELPER = (os.environ.get('A22X_RUNTIME', '').rstrip('/') + '/libexec' if os.environ.get('A22X_RUNTIME') else '/usr/local/libexec') + '/a22x-hfp/d16_select.py'
STATUS = Path('/run/a22x-voice-bt-status')
LINKS = ('Primary Codec', 'Playback_2', 'Capture_2', 'PCM 2')
PROBLEMS = (OSError,ValueError,TypeError,RuntimeError,ImportError,sp.SubprocessError)


class RouteError(RuntimeError):
    pass


def require(ok):
    if not ok:
        raise RouteError('handover rejected')


def sound_card(sound):
    cards=[]
    for path in sound.glob('card[0-9]*'):
        if (path/'id').read_text().strip()==PCM_CARD:
            cards.append(path)
    return cards[0] if len(cards)==1 else None


def has_backend(sound=Path('/sys/class/sound')):
    card=sound_card(sound)
    if not card:
        return False
    roots=[card/'device']
    real=card.resolve(strict=True)
    if real.parent.name=='sound':
        roots.append(real.parents[1])
    return any(all((root/name/'pmdown_time').is_file() for name in LINKS) for root in roots)


def frontends(child=None,sound=Path('/sys/class/sound'),proc=Path('/proc/asound')):
    """Verify ownership of both voice PCMs. No process details leave this check."""
    card=sound_card(sound)
    require(card is not None)
    for pcm in ('pcm1p','pcm4c'):
        base=proc/card.name/pcm
        streams=list(base.glob('sub[0-9]*'))
        require(streams==[base/'sub0'])
        sub=streams[0]
        status=(sub/'status').read_text().strip()
        if child is None:
            require(status=='closed')
            continue
        require(re.search(r'^state:\s*RUNNING$',status,re.MULTILINE))
        pid=re.search(r'^owner_pid\s*:\s*([0-9]+)$',status,re.MULTILINE)
        require(pid and int(pid[1])==child.proc.pid)
        config=(sub/'hw_params').read_text()
        for key,value in (('format','S16_LE'),('channels','2'),('access','RW_INTERLEAVED'),
                          ('rate',r'48000(?: \([0-9]+/[0-9]+\))?')):
            require(re.search('^'+key+': '+value+'$',config,re.MULTILINE))


def control_set(contents):
    """The integer 'values=1' in an ALSA declaration is not the switch value."""
    result={}
    for section in re.split(r'^numid=',contents,flags=re.MULTILINE)[1:]:
        name=re.search(r"^([0-9]+),iface=MIXER,name='([^']+)'",section)
        if not name:
            continue
        key=name[2]
        if not (key.startswith(('PCM_2_PB_CH','UL2_CH')) or
                ' PCM_2_CAP_CH' in key or ' DL2_CH' in key):
            continue
        values=re.findall(r'^\s*:\s*values=(on|off|1|0)\s*$',section,re.MULTILINE)
        require(key not in result and len(values)==1 and 'type=BOOLEAN' in section)
        result[key]=values[0] in ('on','1')
    require(set(CONTROLS)<=result.keys())
    return {name for name,enabled in result.items() if enabled}


def session():
    """Only the current local graphical login. No user ID or bus address in configuration."""
    from gi.repository import Gio, GLib
    name='org.freedesktop.login1'
    def query(path,iface,method,args,reply):
        return bus.call_sync(name,path,iface,method,args,GLib.VariantType.new(reply),
                             Gio.DBusCallFlags.NO_AUTO_START,500,None).unpack()[0]

    def prop(path,iface,key):
        return query(path,'org.freedesktop.DBus.Properties','Get',GLib.Variant('(ss)',(iface,key)),'(v)')

    try:
        bus=Gio.bus_get_sync(Gio.BusType.SYSTEM,None)
        seat=query('/org/freedesktop/login1',name+'.Manager','GetSeat',
                   GLib.Variant('(s)',('seat0',)),'(o)')
        sid,path=prop(seat,name+'.Seat','ActiveSession')
        require(sid and path!='/')
        who=query(path,'org.freedesktop.DBus.Properties','GetAll',
                  GLib.Variant('(s)',(name+'.Session',)),'(a{sv})')
        require(who['Id']==sid and who['Seat'][0]=='seat0' and who['Active'] and not who['Remote']
                and who['Class'] in ('user','user-early','user-light','user-early-light')
                and who['Type'] in ('wayland','x11','mir'))
        uid,user=who['User']
        require(type(uid) is int and uid>0)
        runtime=Path(prop(user,name+'.User','RuntimePath'))
        require(runtime.is_absolute() and runtime.resolve(strict=True)==runtime)
        parent=runtime.lstat()
        endpoint=(runtime/'pipewire-0').lstat()
        require(stat.S_ISDIR(parent.st_mode) and parent.st_uid==uid and
                stat.S_ISSOCK(endpoint.st_mode) and endpoint.st_uid==uid)
        return sid,uid,str(runtime)
    except (GLib.Error, KeyError,TypeError,IndexError) as err:
        raise RouteError('no active desktop') from err


class Process:
    def __init__(self,pump):
        self.pump=pump
        self.owner=session()
        _,uid,runtime=self.owner
        try:
            account=pwd.getpwuid(uid)
        except KeyError as err:
            raise RouteError('desktop unavailable') from err
        # The trusted parent never loads PipeWire configuration from a desktop.
        self.proc=sp.Popen([sys.executable,'-IB',HELPER],stdin=sp.PIPE,stdout=sp.PIPE,
             stderr=sp.DEVNULL,bufsize=0,close_fds=True,cwd='/',user=uid,
             group=account.pw_gid,extra_groups=(),
             env={'PATH':os.defpath,'HOME':account.pw_dir,'XDG_RUNTIME_DIR':runtime,
                  'PIPEWIRE_RUNTIME_DIR':runtime,'PIPEWIRE_REMOTE':'pipewire-0'})

    def expect(self,reply,cmd=None,timeout=.28):
        if cmd is not None:
            require(self.proc.stdin.write(cmd)==1)
        end=time.monotonic()+timeout
        while True:
            left=end-time.monotonic()
            require(left>0 and self.proc.poll() is None)
            if select.select([self.proc.stdout],[],[],min(left,.025))[0]:
                require(os.read(self.proc.stdout.fileno(),1)==reply)
                return
            self.pump()

    def alive(self):
        return (self.proc.poll() is None and not select.select([self.proc.stdout],[],[],0)[0])

    def same_desktop(self):
        return self.owner==session()

    def stop(self):
        p=self.proc
        if p.poll() is None:
            try:
                p.stdin.write(b'q')
            except OSError:
                pass
            try:
                p.wait(timeout=.35)
            except sp.TimeoutExpired:
                p.terminate()
                p.wait(timeout=.35)
        require(p.poll() is not None)
        p.stdout.close()
        p.stdin.close()


class Mixer:
    frontends=staticmethod(frontends)

    def __init__(self,env):
        self.v=env

    @staticmethod
    def run(*args):
        return sp.run(['/usr/bin/amixer','-c',PCM_CARD,*args],text=True,check=True,
                      capture_output=True,timeout=.45,env={'LANG':'C','PATH':os.defpath}).stdout

    def snapshot(self):
        return control_set(self.run('contents'))

    def change(self,key,enabled):
        require(key in CONTROLS)
        self.run('-q','cset',"name='%s'" % key,'on' if enabled else 'off')

    def local(self,rows):
        # Ordinary a22x-voice logs and continues on mixer failures. While
        # switching the microphone, a partial route must never be unmuted.
        for key,value in rows:
            self.run('-q','cset',"name='%s'" % key,value)

    def check_direct(self,wanted):
        # The driver reports its last successful routing operation, not a
        # register dump. Confirm both the write and the independent read.
        check=Path(self.v['D'])/'aud-route'
        require(check.read_text().strip()==str(int(wanted)))

    def direct(self,enabled):
        self.v['put']('aud-route',str(int(enabled)))
        self.check_direct(enabled)

    def verify(self,active):
        self.check_direct(False)
        require(self.snapshot()==set(active))


class Switch:
    def __init__(self,voice,mixer=None,start=Process,backend=has_backend,status=STATUS):
        self.v=voice
        self.mx=mixer or Mixer(voice)
        self.start=start
        self.backend=backend
        self.status=status
        self.generation=None
        self.child=None
        self.owned=[]
        self.detached=False
        self.mute_pending=False
        self.active=False
        self.blocked=False
        self.last_check=0
        self.mute=True

    @property
    def exclusive(self):
        return self.mute_pending or self.detached or self.blocked or self.active or bool(self.owned)

    def publish(self,tag):
        if not self.generation:
            return
        try:
            tmp=self.status.with_name(self.status.name+'.new')
            with tmp.open('w') as stream:
                stream.write(f'{self.generation} {tag}\n')
            os.replace(tmp,self.status)
        except OSError:
            self.v['log']('Bluetooth status unavailable')

    def ack(self,name,mute):
        op=self.v[name]
        self.v['mailbox'](op,int(mute))
        require(self.v['wait'](op|0x8000,.40))

    def quiet(self):
        # Speak only through one path. Gate the uplink first.
        self.ack('UL_MUTE',True)
        self.ack('DL_MUTE',True)

    def notify(self):
        op=self.v['SPEECH_ROUTING']
        self.v['send_info'](op,self.v['cur']['rate'],3)
        require(self.v['wait'](op|0x8000,.65))

    def request(self):
        current=self.v['ctl_wanted']()
        require(current.get('bt')==self.generation and current['route']=='bluetooth')
        return bool(current['mute'])

    def enter(self):
        require(self.backend() and self.v['cur']['rate']==48000)
        self.mx.frontends()
        self.mx.check_direct(True)
        require(self.mx.snapshot()<=DIRECT)
        self.child=self.start(self.v['receive'])
        self.child.expect(b'L',timeout=5.5)
        require(self.child.same_desktop())
        self.request()
        self.mx.frontends()
        self.mute=bool(self.v['cur']['mute'])
        # Record intent before the first potentially partial write.
        self.mute_pending=True
        self.quiet()
        self.detached=True
        self.mx.direct(False)
        self.mx.verify(())
        self.mx.local(self.v['OUT_OFF'])
        for key in CONTROLS:
            self.owned.append(key)
            self.mx.change(key,True)
        self.mx.verify(CONTROLS)
        self.child.expect(b'P',b'o',1.65)
        self.mx.frontends(self.child)
        self.mx.verify(CONTROLS)
        self.notify()
        muted=self.request()
        self.child.expect(b'M' if muted else b'U',b'm' if muted else b'u')
        require(self.child.alive() and self.child.same_desktop())
        self.ack('DL_MUTE',False)
        if self.request()!=muted:
            raise RouteError('control changed')
        self.ack('UL_MUTE',muted)
        self.mute=muted
        self.active=True
        self.mute_pending=False
        self.last_check=time.monotonic()
        self.v['cur']['mute']=int(muted)
        self.publish('active')
        self.v['log']('Bluetooth voice active')

    def disconnect(self):
        if self.child is not None:
            self.child.stop()
            self.child=None
        for key in list(reversed(self.owned)):
            self.mx.change(key,False)
            self.owned.remove(key)

    def leave(self,route,mic):
        """Mute, close the ALSA front ends, remove our own crosspoints,
        then restore the direct path. Unknown state never becomes 'active'."""
        self.active=False
        was_direct=not self.detached
        touched=self.mute_pending or self.detached
        try:
            if not was_direct:
                self.quiet()
            self.disconnect()
            if was_direct and self.mute_pending:
                # The old path was never released. A mailbox timeout still
                # warrants restoring its two mute controls before returning.
                self.mx.check_direct(True)
                self.ack('DL_MUTE',False)
                muted=bool(self.v['ctl_wanted']()['mute'])
                self.ack('UL_MUTE',muted)
                self.v['cur']['mute']=int(muted)
            if not was_direct:
                self.mx.frontends()
                self.mx.verify(())
                config=self.v['MIC_HEADSET'] if mic=='headset' else self.v['MIC_PHONE']
                self.mx.local(self.v['OUT_OFF']+self.v['OUT'][route]+config)
                self.mx.direct(True)
                self.notify()
                self.ack('DL_MUTE',False)
                # Re-read mute. The control file can change during FE teardown.
                muted=bool(self.v['ctl_wanted']()['mute'])
                self.ack('UL_MUTE',muted)
                self.v['cur'].update(route=route,mic=mic,mute=int(muted))
            self.detached=False
            self.mute_pending=False
            self.publish('reverted')
            self.v['log']('Bluetooth voice returned to local audio')
        except PROBLEMS:
            # Even without a mute acknowledgement terminate the child to
            # prevent stuck microphone audio. Do not mix the local microphone.
            self.blocked=True
            try:
                self.disconnect()
            except PROBLEMS:
                pass
            self.publish('blocked')
            self.v['log']('Bluetooth cleanup unconfirmed, route held')
        # A concurrent mute request supersedes the caller's old snapshot.
        # Let the next tick evaluate any route change on fresh controls.
        return self.blocked or touched

    def shutdown(self):
        try:
            if self.exclusive:
                self.quiet()
        except PROBLEMS:
            pass
        try:
            self.disconnect()
            if self.detached:
                self.mx.frontends()
                self.mx.verify(())
        except PROBLEMS:
            self.blocked=True
        self.active=False
        self.publish('blocked' if self.blocked else 'reverted')

    def step(self,wanted,route,mic):
        if self.blocked:
            return True
        token=wanted.get('bt') if wanted['route']=='bluetooth' else None
        muted=bool(wanted['mute'])
        if self.active and token!=self.generation:
            return self.leave(route,mic)
        if not token:
            return False
        if not self.active:
            if token==self.generation:
                return False
            self.generation=token
            try:
                self.enter()
                return True
            except PROBLEMS as e:
                import traceback
                where=' '.join('%s:%d' % (os.path.basename(f.filename),f.lineno)
                               for f in traceback.extract_tb(e.__traceback__)[-4:])
                self.v['log']('Bluetooth enter failed: %s %s at %s' % (type(e).__name__,str(e)[:60],where))
                return self.leave(route,mic)
        try:
            require(self.child.alive())
            if time.monotonic()-self.last_check>=1.0:
                require(self.child.same_desktop())
                self.mx.frontends(self.child)
                self.mx.verify(CONTROLS)
                self.last_check=time.monotonic()
            if muted!=self.mute:
                self.child.expect(b'M' if muted else b'U',b'm' if muted else b'u')
                self.ack('UL_MUTE',muted)
                self.v['cur']['mute']=int(muted)
                self.mute=muted
            return True
        except PROBLEMS:
            return self.leave(route,mic)
