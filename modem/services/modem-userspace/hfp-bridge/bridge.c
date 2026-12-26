/* SPDX-License-Identifier: GPL-2.0-or-later */ /* A22x D16. Unprivileged PipeWire client. Only explicit serial-pinned links.
 * Lifecycle on private stdio: L=graph linked, w=warm up the BT link (local voice
 * path untouched), B=BT link delivers, o=open PCM, P=PCM ready,
 * m/u=mute/unmute transmit, M/U=applied, t/n=tone of a ringing peer on/off,
 * T/N=applied, q=close, F=lost or failed.
 * No dialler, modem command endpoint, mixer control, speaker fallback or
 * PulseAudio default device is opened by this process. */
#include "media.h"
#include "grace.h"
#include <syslog.h>
#include <pipewire/pipewire.h>
#include <pipewire/filter.h>
#include <pipewire/link.h>
#include <pipewire/node.h>
#include <spa/utils/string.h>
#include <errno.h>
#include <inttypes.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <time.h>

struct bridge;
struct route {
    struct bridge *b;
    unsigned index;
    uint64_t serial, port_serial;
    uint32_t node_id, port_id, port_parent, self_port, device_id, link_id;
    struct pw_node *node;
    struct pw_link *link;
    struct spa_hook node_events, link_events;
    bool valid, active;
    uint64_t lost_at; /* a link left ACTIVE at this time; 0 when it is up */
};
enum phase { FIND, LINKING, LINKED, OPENING, LIVE, FAILED, END };
struct bridge {
    struct pw_main_loop *loop;
    struct pw_context *context;
    struct pw_core *core;
    struct pw_registry *registry;
    struct pw_filter *filter;
    struct spa_hook registry_events, core_events, filter_events;
    struct spa_source *timer, *control;
    struct media *media;
    struct route leg[2]; /* 0 headset mic -> TX, 1 RX -> headset speaker */
    uint32_t id, pulse;
    uint64_t deadline, last_audio;
    bool streaming, warming, warmed;
    enum phase phase;
    void *mic, *ear;
    char name[64];
#ifdef D16_FIXTURE
    int failure_line;
#endif
};
static uint64_t milliseconds(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC,&t);
    return 1000ULL*t.tv_sec+t.tv_nsec/1000000;
}
static bool report(char c) {
    return write(STDOUT_FILENO,&c,1)==1;
}
static void fail_at(struct bridge *b, int line) {
    if (b->phase>=FAILED) return;
    media_fault(b->media);
#ifdef D16_FIXTURE
    b->failure_line=line;
#else
    if (b->phase<FAILED)
        syslog(LOG_WARNING,"a22x-hfp-bridge: fail at %d phase %d cycles %u",line,(int)b->phase,
               b->media?media_cycles(b->media):0);
#endif
    b->phase=FAILED;
    b->deadline=milliseconds()+2500;
    /* Hold the PCM handles, producing no audio, until the route owner
     * has time to mute the speech engine and send its stop request. */
    if (!report('F')) pw_main_loop_quit(b->loop);
}
#define fail(b) fail_at((b),__LINE__)

static const char *prop(const struct spa_dict *p,const char *name) {
    return p ? spa_dict_lookup(p,name) : NULL;
}
static uint64_t number(const char *text) {
    char *end=NULL;
    if (!text || !*text || strspn(text,"0123456789")!=strlen(text)) return UINT64_MAX;
    errno=0;
    uint64_t v=strtoull(text,&end,10);
    return errno || *end ? UINT64_MAX : v;
}
static uint32_t get_id(const struct spa_dict *p,const char *key) {
    uint64_t n=number(prop(p,key));
    return n>=PW_ID_ANY ? PW_ID_ANY : (uint32_t)n;
}
static bool eq(const struct spa_dict *p,const char *key,const char *v) {
    const char *s=prop(p,key);
    return s && !strcmp(s,v);
}
static bool hfp(const struct spa_dict *p) {
    const char *codec=prop(p,"api.bluez5.codec");
    const char *profile=prop(p,"api.bluez5.profile");
    const char *ch=prop(p,"audio.channels");
    const char *rate=prop(p,"audio.rate");
    const char *api=prop(p,"device.api");
    return codec && !strcasecmp(codec,"msbc") && profile &&
        (!strcmp(profile,"headset-head-unit") || !strcmp(profile,"headset-head-unit-msbc")) &&
        (!api || !strcmp(api,"bluez5")) &&
        (!ch || number(ch)==1) && (!rate || number(rate)==16000);
}

static void on_node(void *data,const struct pw_node_info *info) {
    struct route *r=data;
    if (info->id!=r->node_id || info->state==PW_NODE_STATE_ERROR) {
        fail(r->b);
        return;
    }
    if (!info->props || !(info->change_mask & PW_NODE_CHANGE_MASK_PROPS)) return;
    const struct spa_dict *p=info->props;
    const uint32_t dev=get_id(p,PW_KEY_DEVICE_ID);
    if (!hfp(p) || dev==PW_ID_ANY ||
        !(eq(p,PW_KEY_MEDIA_CLASS,r->index?"Audio/Sink":"Audio/Source") ||
          (!r->index && eq(p,PW_KEY_MEDIA_CLASS,"Audio/Source/Internal"))) ||
        number(prop(p,PW_KEY_OBJECT_SERIAL))!=r->serial ||
        (r->valid && dev!=r->device_id)) {
        fail(r->b);
        return;
    }
    r->device_id=dev;
    r->valid=true;
}
static const struct pw_node_events node_events={PW_VERSION_NODE_EVENTS, .info=on_node};

static bool endpoints(const struct route *r, uint32_t out_id,uint32_t out_port,
                       uint32_t in_id,uint32_t in_port) {
    if (r->index==0)
        return out_id==r->node_id && out_port==r->port_id &&
               in_id==r->b->id && in_port==r->self_port;
    return out_id==r->b->id && out_port==r->self_port &&
           in_id==r->node_id && in_port==r->port_id;
}
/* A link may drop out of ACTIVE for a moment (PAUSED while the Bluetooth
 * transport is re-acquired) with the eSCO audio still flowing. Give it a short
 * grace; an ERROR, a changed endpoint or a link that stays down still fails. */
static void on_link(void *data,const struct pw_link_info *info) {
    struct route *r=data;
    bool live=info->state==PW_LINK_STATE_ACTIVE;
    if (info->state<0 ||
        !endpoints(r,info->output_node_id,info->output_port_id,
                     info->input_node_id,info->input_port_id)) {
        fail(r->b);
        return;
    }
    if (r->active && !live) {
        if (r->b->phase<LINKED) { fail(r->b); return; }
        if (!r->lost_at) r->lost_at=milliseconds();
        return;
    }
    if (live) r->lost_at=0;
    r->active=live;
}
static const struct pw_link_events link_events={PW_VERSION_LINK_EVENTS,.info=on_link};

/* The voice in and out of the call passes this bridge alone. Other links of the
 * headset are none of its business: a key tone, a message or music that has not
 * paused yet play to the same sink and PipeWire mixes them, and WirePlumber keeps
 * its own reader of the microphone. They come and go at any time, also while the
 * profile changes, and must not end the call on the headset. */
static void seen_link(struct bridge *b,uint32_t id,const struct spa_dict *p) {
    uint32_t out=get_id(p,PW_KEY_LINK_OUTPUT_NODE), in=get_id(p,PW_KEY_LINK_INPUT_NODE),
        from=get_id(p,PW_KEY_LINK_OUTPUT_PORT), to=get_id(p,PW_KEY_LINK_INPUT_PORT);
    if (in==PW_ID_ANY || out==PW_ID_ANY) return;
    for (unsigned i=0;i<2;++i) {
        struct route *r=b->leg+i;
        if (b->phase!=FIND && endpoints(r,out,from,in,to) && r->link_id==PW_ID_ANY) {
            r->link_id=id;
            return;
        }
    }
    /* Nothing else speaks into the call or takes the voice of the other side, and
     * the headset does not hear its own microphone. */
    if (b->id!=PW_ID_ANY && (in==b->id || out==b->id)) { fail(b); return; }
    if (b->leg[0].node_id!=PW_ID_ANY && out==b->leg[0].node_id && in==b->leg[1].node_id) fail(b);
}
static void seen(void *data,uint32_t id,uint32_t permissions,const char *type,
                 uint32_t version,const struct spa_dict *p) {
    (void)permissions;
    struct bridge *b=data;
    if (!p || b->phase>=FAILED) return;
    uint64_t serial=number(prop(p,PW_KEY_OBJECT_SERIAL));
    if (!strcmp(type,PW_TYPE_INTERFACE_Node)) {
        if (eq(p,PW_KEY_NODE_NAME,b->name)) {
            if (b->id!=PW_ID_ANY) { fail(b); return; }
            b->id=id;
        }
        for (unsigned i=0;i<2;++i) {
            struct route *r=b->leg+i;
            if (serial!=r->serial) continue;
            /* PipeWire 1.4 / WirePlumber 0.5 publish the HFP SCO source as Audio/Source/Internal. */
            if (r->node || !(eq(p,PW_KEY_MEDIA_CLASS,i?"Audio/Sink":"Audio/Source") ||
                             (!i && eq(p,PW_KEY_MEDIA_CLASS,"Audio/Source/Internal")))) {
                fail(b);
                return;
            }
            r->node_id=id;
            r->node=pw_registry_bind(b->registry,id,type,SPA_MIN((uint32_t)PW_VERSION_NODE,version),0);
            if (!r->node) { fail(b); return; }
            pw_node_add_listener(r->node,&r->node_events,&node_events,r);
        }
    } else if (!strcmp(type,PW_TYPE_INTERFACE_Port)) {
        uint32_t parent=get_id(p,PW_KEY_NODE_ID);
        for (unsigned i=0;i<2;++i) {
            struct route *r=b->leg+i;
            /* PipeWire 1.4 pw-dump reports an internal port serial that differs from the registry
             * global serial; also accept the single non-monitor port of the selected node. */
            if (serial==r->port_serial ||
                (r->node_id!=PW_ID_ANY && parent==r->node_id && eq(p,PW_KEY_PORT_DIRECTION,i?"in":"out") &&
                 !eq(p,PW_KEY_PORT_MONITOR,"true"))) {
                if (r->port_id!=PW_ID_ANY || !eq(p,PW_KEY_PORT_DIRECTION,i?"in":"out") ||
                    eq(p,PW_KEY_PORT_MONITOR,"true")) {
                    fail(b);
                    return;
                }
                r->port_id=id; r->port_parent=parent;
            }
            if (b->id!=PW_ID_ANY && parent==b->id && eq(p,PW_KEY_PORT_DIRECTION,i?"out":"in")) {
                if (r->self_port!=PW_ID_ANY) { fail(b); return; }
                r->self_port=id;
            }
        }
    } else if (!strcmp(type,PW_TYPE_INTERFACE_Link)) seen_link(b,id,p);
}
static void removed(void *data,uint32_t id) {
    struct bridge *b=data;
    if (id==b->id) fail(b);
    for (unsigned i=0;i<2;++i) {
        const struct route *r=b->leg+i;
        if (id==r->node_id || id==r->port_id || id==r->self_port ||
            id==r->link_id || id==r->device_id)
            fail(b);
    }
}
static const struct pw_registry_events registry_events={
    PW_VERSION_REGISTRY_EVENTS,.global=seen,.global_remove=removed
};
static bool link_one(struct route *r) {
    struct bridge *b=r->b;
    struct pw_properties *p=pw_properties_new(PW_KEY_OBJECT_LINGER,"false",
                                               PW_KEY_LINK_PASSIVE,"false",NULL);
    if (!p) return false;
    pw_properties_setf(p,PW_KEY_LINK_OUTPUT_NODE,"%u",r->index?b->id:r->node_id);
    pw_properties_setf(p,PW_KEY_LINK_OUTPUT_PORT,"%u",r->index?r->self_port:r->port_id);
    pw_properties_setf(p,PW_KEY_LINK_INPUT_NODE,"%u",r->index?r->node_id:b->id);
    pw_properties_setf(p,PW_KEY_LINK_INPUT_PORT,"%u",r->index?r->port_id:r->self_port);
    r->link=pw_core_create_object(b->core,"link-factory",PW_TYPE_INTERFACE_Link,
                                  PW_VERSION_LINK,&p->dict,0);
    pw_properties_free(p);
    if (!r->link) return false;
    pw_link_add_listener(r->link,&r->link_events,&link_events,r);
    return true;
}
static bool complete(const struct bridge *b) {
    if (b->id==PW_ID_ANY || pw_filter_get_node_id(b->filter)!=b->id) return false;
    for (unsigned i=0;i<2;++i) {
        const struct route *r=b->leg+i;
        if (!r->valid || r->node_id==PW_ID_ANY || r->port_id==PW_ID_ANY ||
            r->self_port==PW_ID_ANY || r->port_parent!=r->node_id) return false;
    }
    return true;
}
static void check(void *data,uint64_t exp) {
    (void)exp;
    struct bridge *b=data;
    uint64_t now=milliseconds();
    if (b->phase==FAILED) {
        if (now>=b->deadline) pw_main_loop_quit(b->loop);
        return;
    }
    if (b->phase==END) return;
    if (media_failed(b->media) || (b->phase!=LIVE && now>b->deadline)) {
        fail(b); return;
    }
    if (b->phase==FIND && complete(b)) {
        b->phase=LINKING;
        if (b->leg[0].device_id!=b->leg[1].device_id ||
            !link_one(b->leg) || !link_one(b->leg+1)) {
            fail(b); return;
        }
    }
    for (unsigned i=0;i<2;++i)
        if (link_down_too_long(b->leg[i].lost_at,now)) { fail(b); return; }
    unsigned count=media_progress(b->media);
    if (b->pulse!=count) { b->last_audio=now; b->pulse=count; }
    if (b->phase==LINKING && b->streaming && b->leg[0].active && b->leg[1].active &&
        b->leg[0].link_id!=PW_ID_ANY && b->leg[1].link_id!=PW_ID_ANY &&
        media_graph_started(b->media)) {
        b->phase=LINKED;
        b->deadline=now+5000;
        if (!report('L')) fail(b);
    }
    if (b->phase>=LINKED && now-b->last_audio>250) {
        fail(b); return;
    }
    if (b->warming && media_warm_ready(b->media)) {
        b->warming=false;
        b->warmed=true;
        b->deadline=now+5000;
        if (!report('B')) fail(b);
    }
    if (b->phase==OPENING || b->phase==LIVE) {
        if (media_tick(b->media)<0) { fail(b); return; }
        if (b->phase==OPENING && media_ready(b->media)) {
            b->phase=LIVE;
            if (!report('P')) fail(b);
        }
    }
}
static void ctl(void *data,int fd,uint32_t events) {
    struct bridge *b=data;
    char c;
    if ((events & (SPA_IO_ERR|SPA_IO_HUP)) || read(fd,&c,1)!=1 || c=='q') {
        media_fault(b->media);
        if (b->phase!=FAILED) b->phase=END;
        pw_main_loop_quit(b->loop);
        return;
    }
    if (c=='w' && b->phase==LINKED && !b->warming && !b->warmed) {
        if (media_warm(b->media)<0) { fail(b); return; }
        b->warming=true;
        b->deadline=milliseconds()+4000;
        return;
    }
    if (c=='o' && b->phase==LINKED && !b->warming) {
        if (media_start(b->media)<0) { fail(b); return; }
        b->phase=OPENING;
        b->deadline=milliseconds()+1300;
        return;
    }
    if ((c=='m'||c=='u') && b->phase==LIVE) {
        media_voice(b->media,c=='m');
        if (media_failed(b->media) || !report(c=='m'?'M':'U')) fail(b);
        return;
    }
    if ((c=='t'||c=='n') && b->phase==LIVE) {
        media_ring(b->media,c=='t');
        if (!report(c=='t'?'T':'N')) fail(b);
        return;
    }
    fail(b);
}
static void audio(void *data,struct spa_io_position *position) {
    struct bridge *b=data;
    uint32_t n=position->clock.duration;
    float *in=pw_filter_get_dsp_buffer(b->mic,n);
    float *out=pw_filter_get_dsp_buffer(b->ear,n);
    media_rt(b->media,in,out,n,position->clock.rate.num==1 ? position->clock.rate.denom : 0);
}
static void state(void *data,enum pw_filter_state old,enum pw_filter_state next,const char *error) {
    (void)old;(void)error;
    struct bridge *b=data;
    if (next<0 || (b->streaming && next!=PW_FILTER_STATE_STREAMING)) fail(b);
    b->streaming=next==PW_FILTER_STATE_STREAMING;
}
static const struct pw_filter_events filter_events={
    PW_VERSION_FILTER_EVENTS,.state_changed=state,.process=audio
};
static void core_error(void *data,uint32_t id,int seq,int res,const char *error) {
    (void)id;(void)seq;(void)res;(void)error;
    fail(data);
}
static const struct pw_core_events core_events={PW_VERSION_CORE_EVENTS,.error=core_error};
static void *port(struct bridge *b,int out) {
    return pw_filter_add_port(b->filter,out?PW_DIRECTION_OUTPUT:PW_DIRECTION_INPUT,
        PW_FILTER_PORT_FLAG_MAP_BUFFERS,sizeof(int),
        pw_properties_new(PW_KEY_FORMAT_DSP,"32 bit float mono audio",
            PW_KEY_AUDIO_CHANNEL,"MONO", PW_KEY_PORT_NAME,out?"to-hfp":"from-hfp",
            PW_KEY_PORT_MONITOR,"false",NULL),NULL,0);
}
static int init(struct bridge *b) {
    b->media=media_new();
    b->loop=pw_main_loop_new(NULL);
    if (!b->media || !b->loop) return -1;
    struct pw_loop *loop=pw_main_loop_get_loop(b->loop);
    b->context=pw_context_new(loop,NULL,0);
    if (!b->context) return -1;
    b->core=pw_context_connect(b->context,NULL,0);
    if (!b->core) return -1;
    pw_core_add_listener(b->core,&b->core_events,&core_events,b);
    b->registry=pw_core_get_registry(b->core,PW_VERSION_REGISTRY,0);
    if (!b->registry) return -1;
    pw_registry_add_listener(b->registry,&b->registry_events,&registry_events,b);
    snprintf(b->name,sizeof b->name,"a22x.hfp.%ld",(long)getpid());
    b->filter=pw_filter_new(b->core,b->name,pw_properties_new(
        PW_KEY_NODE_NAME,b->name,PW_KEY_MEDIA_TYPE,"Audio", PW_KEY_MEDIA_CATEGORY,"Filter",
        PW_KEY_MEDIA_ROLE,"Communication",PW_KEY_NODE_AUTOCONNECT,"false",
        PW_KEY_NODE_DONT_RECONNECT,"true","node.dont-move","true","node.dont-fallback","true",
        PW_KEY_NODE_LATENCY,"240/48000",PW_KEY_NODE_RATE,"1/48000",NULL));
    if (!b->filter) return -1;
    pw_filter_add_listener(b->filter,&b->filter_events,&filter_events,b);
    b->mic=port(b,0); b->ear=port(b,1);
    if (!b->mic || !b->ear || pw_filter_connect(b->filter,PW_FILTER_FLAG_RT_PROCESS,NULL,0)<0)
        return -1;
    b->timer=pw_loop_add_timer(loop,check,b);
    b->control=pw_loop_add_io(loop,STDIN_FILENO,SPA_IO_IN|SPA_IO_ERR|SPA_IO_HUP,false,ctl,b);
    if (!b->timer || !b->control) return -1;
    struct timespec interval={.tv_nsec=5000000};
    b->deadline=milliseconds()+3000;
    return pw_loop_update_timer(loop,b->timer,&interval,&interval,false);
}

static void cleanup(struct bridge *b) {
    b->phase=END;
    if (b->media) media_fault(b->media);
    if (b->timer) pw_loop_destroy_source(pw_main_loop_get_loop(b->loop),b->timer);
    if (b->control) pw_loop_destroy_source(pw_main_loop_get_loop(b->loop),b->control);
    for (unsigned i=0;i<2;++i) {
        struct route *r=b->leg+i;
        if (r->link) pw_proxy_destroy((struct pw_proxy *)r->link);
        if (r->node) pw_proxy_destroy((struct pw_proxy *)r->node);
    }
    if (b->filter) pw_filter_destroy(b->filter);
    if (b->registry) pw_proxy_destroy((struct pw_proxy *)b->registry);
    if (b->core) pw_core_disconnect(b->core);
    if (b->context) pw_context_destroy(b->context);
    if (b->loop) pw_main_loop_destroy(b->loop);
    media_free(b->media);
}
int main(int argc,char **argv) {
    if (argc!=5 || !geteuid()) return 2;
#ifdef D16_FIXTURE
    if (!getenv("PIPEWIRE_REMOTE") || strncmp(getenv("PIPEWIRE_REMOTE"),"d16-",4)) return 2;
#endif
    struct bridge b={.id=PW_ID_ANY};
    uint64_t keys[4];
    for (unsigned i=0;i<4;++i) {
        keys[i]=number(argv[i+1]);
        if (!keys[i] || keys[i]==UINT64_MAX) return 2;
        for (unsigned j=0;j<i;++j) if (keys[j]==keys[i]) return 2;
    }
    for (unsigned i=0;i<2;++i) {
        struct route *r=b.leg+i;
        r->index=i; r->b=&b;
        r->serial=keys[2*i]; r->port_serial=keys[2*i+1];
        r->node_id=r->port_id=r->port_parent=r->self_port=r->device_id=r->link_id=PW_ID_ANY;
    }
    signal(SIGPIPE,SIG_IGN);
    pw_init(&argc,&argv);
    int ok=init(&b);
    if (ok>=0) pw_main_loop_run(b.loop);
    int code=(ok>=0 && b.phase==END)?0:1;
#ifdef D16_FIXTURE
    if (b.failure_line) fprintf(stderr,"fixture failure at branch %d\n",b.failure_line);
#endif
    cleanup(&b);
    pw_deinit();
    return code;
}
