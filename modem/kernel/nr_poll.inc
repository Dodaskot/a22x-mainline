/* SPDX-License-Identifier: GPL-2.0-only */ /* Original normal producer contract: descriptor204, RAW offsets in feature16.
 * This code has no physical pointer or variable-command interface. */
struct nr_plan { nr_u32 count,offset[8],length[8],inline_bytes,total; };

static int plan_descriptor(struct nr *p,const unsigned char d[204],struct nr_plan *plan)
{
    nr_u32 i,total,off,n;
    plan->count=nr_wire_u32(d);plan->inline_bytes=nr_wire_u32(d+0x44);
    if(!plan->count || plan->count>8 || plan->inline_bytes>64 || nr_wire_u32(d+0x48))
        return fail(p,NR_DESCRIPTOR,NR_CB_NONE,0);
    for(i=0x4c+plan->inline_bytes;i<204;++i)
        if(d[i])return fail(p,NR_DESCRIPTOR,NR_CB_NONE,0);
    total=plan->inline_bytes;
    for(i=0;i<8;++i){
        off=nr_wire_u32(d+4+4*i);n=nr_wire_u32(d+0x24+4*i);
        if(i>=plan->count){
            if(off||n)return fail(p,NR_DESCRIPTOR,NR_CB_NONE,0);
            continue;
        }
        if(!n || off>NR_RAW_BYTES || n>NR_RAW_BYTES-off || n>68U-total)
            return fail(p,NR_DESCRIPTOR,NR_CB_NONE,0);
        plan->offset[i]=off;plan->length[i]=n;total+=n;
    }
    if(total<52 || total>68)return fail(p,NR_DESCRIPTOR,NR_CB_NONE,0);
    plan->total=total;
    return NR_OK;
}

static int copy_candidate(struct nr *p,const unsigned char d[204],
                          const struct nr_plan *plan,unsigned char out[68])
{
    nr_u32 i,pos=plan->inline_bytes;int r;
    for(i=0;i<68;++i)out[i]=0;
    for(i=0;i<pos;++i)out[i]=d[0x4c+i];
    for(i=0;i<plan->count;++i){
        ++p->receipt.raw_reads;
        p->receipt.raw_bytes+=plan->length[i];
        if((r=read_bytes(p,NR_RAW,plan->offset[i],out+pos,plan->length[i]))!=0)return r;
        pos+=plan->length[i];
    }
    return NR_OK;
}

int nr_poll(struct nr *p)
{
    nr_u32 dl[8],ul[8],page,next,i;
    unsigned char hdr[8],hdr2[8],desc[204],desc2[204],reply[68],reply2[68];
    struct nr_plan plan;int r;
    if(!p||!p->initialized)return NR_INVALID;
    p->operation=NR_OP_POLL;
    if(p->state!=NR_PUBLISHED||!p->receipt.published)return fail(p,NR_STATE,NR_CB_NONE,0);
    if(p->receipt.polls>=NR_MAX_POLLS)return fail(p,NR_LIMIT,NR_CB_NONE,0);
    ++p->receipt.polls;
    if((r=guard(p))!=0 || (r=read_half(p,DL_CONTROL,dl))!=0 ||
       (r=read_half(p,UL_CONTROL,ul))!=0 || (r=progress(p,dl,ul))!=0)return r;
    if(dl[3]==dl[4])return NR_AGAIN;
    page=p->dl_read;p->receipt.dl_page=page;
    if((r=order(p))!=0 || (r=read_bytes(p,NR_DL,page*DL_SIZE,hdr,8))!=0)return r;
    for(i=0;i<8;++i)p->receipt.observed_header[i]=hdr[i];
    if(nr_wire_u32(hdr)!=COMMITTED||nr_wire_u32(hdr+4)!=204)return fail(p,NR_FRAME,NR_CB_NONE,0);
    if((r=read_bytes(p,NR_DL,page*DL_SIZE+8,desc,204))!=0)return r;
    for(i=0;i<204;++i)p->receipt.observed_descriptor[i]=desc[i];
    if((r=plan_descriptor(p,desc,&plan))!=0)return r;
    p->receipt.descriptor_valid=1;
    if((r=copy_candidate(p,desc,&plan,reply))!=0)return r;
    for(i=0;i<68;++i)p->receipt.observed_reply[i]=reply[i];
    if(plan.total!=68||!nr_reply_prefix_valid(reply,&p->receipt.encoding))
        return fail(p,NR_FRAME,NR_CB_NONE,0);
    if(nr_wire_u32(reply+48)!=p->token)return fail(p,NR_TOKEN,NR_CB_NONE,0);
    if(!equal_bytes(reply+52,p->nonce,16))return fail(p,NR_NONCE,NR_CB_NONE,0);
    if((r=order(p))!=0 || (r=read_bytes(p,NR_DL,page*DL_SIZE+8,desc2,204))!=0 ||
       (r=read_bytes(p,NR_DL,page*DL_SIZE,hdr2,8))!=0)return r;
    if(!equal_bytes(desc,desc2,204)||!equal_bytes(hdr,hdr2,8))return fail(p,NR_UNSTABLE,NR_CB_NONE,0);
    if((r=copy_candidate(p,desc2,&plan,reply2))!=0 || (r=order(p))!=0 ||
       (r=read_bytes(p,NR_DL,page*DL_SIZE+8,desc2,204))!=0 ||
       (r=read_bytes(p,NR_DL,page*DL_SIZE,hdr2,8))!=0 ||
       (r=read_half(p,DL_CONTROL,dl))!=0 || (r=read_half(p,UL_CONTROL,ul))!=0 ||
       (r=progress(p,dl,ul))!=0)return r;
    if(!equal_bytes(hdr,hdr2,8)||!equal_bytes(desc,desc2,204)||!equal_bytes(reply,reply2,68)||dl[3]==dl[4])
        return fail(p,NR_UNSTABLE,NR_CB_NONE,0);
    p->receipt.reply_validated=1;next=(page+1)%DL_COUNT;
    if((r=write_word(p,NR_CONTROL,DL_CONTROL+12,next,NR_E_DL_READ))!=0)return r;
    p->dl_read=next;
    if((r=order(p))!=0 || (r=write_word(p,NR_CONTROL,DL_CONTROL+8,next,NR_E_DL_FREE))!=0)return r;
    p->dl_free=next;
    if((r=order(p))!=0)return r;
    p->receipt.reply_collected=1;p->state=NR_COMPLETE;
    return NR_REPLY;
}
