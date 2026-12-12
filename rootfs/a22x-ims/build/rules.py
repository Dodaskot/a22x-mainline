"""Select an unambiguous LTE voice profile with a supported IMS transport."""
import collections
import re

QUALIFIERS = ('subset','gid1','gid2','spname')
BOUNDS = {'secure_client_port':(1024,65525), 'secure_server_port':(1024,65535),
          'ringing_timer':(20,300), 'ringback_timer':(20,300), 'subscriber_timer':(60,604800)}
FEATURES = ('use_precondition','delay_pcscf_change_during_call','subscribe_for_reg',
            'enable_gruu','support_3gpp_ussi','support_ipsec','need_transport_in_contact')

def select(rows, profiles):
    """No guess for a virtual operator or multiple incompatible configurations."""
    default, *specific = profiles
    if default.get('name')!='default' or default.get('mnoname')!='DEFAULT':
        raise ValueError('unknown base')
    result={}
    detail=collections.Counter()
    by_name=collections.defaultdict(list)
    by_network=collections.defaultdict(list)
    for row in rows:
        key=row['mccmnc']
        if re.fullmatch('[0-9]{5}f',key):
            detail['non_numeric_placeholder']+=1
            continue
        if not re.fullmatch('[0-9]{5,6}',key):
            raise ValueError('bad network')
        by_network[key].append(row)
    for p in specific:
        if p.get('pdn')=='ims':
            by_name[p['mnoname'].casefold()].append(p)
    for key, group in by_network.items():
        names={r['mnoname'].partition('@')[0].casefold() for r in group}
        if len(names)!=1 or not any(all(row[q]=='' for q in QUALIFIERS) for row in group):
            detail['ambiguous_network']+=1
            continue
        choices=by_name[names.pop()]
        if len(choices)!=1:
            detail['missing_or_multiple_profiles']+=1
            continue
        p=choices[0]
        if p.get('enabled',2) not in (1,2) or not any(
                n.get('enabled') is True and 'lte' in n.get('type','').split(',')
                and 'mmtel' in n.get('services',()) for n in p.get('network',())):
            detail['no_explicit_lte_voice']+=1
            continue
        merged={**default,**p}
        if merged.get('ipver') not in ('ipv6','ipv4v6') or merged.get('transport') not in ('udp-preferred','udp'):
            detail['other_access']+=1
            continue
        if merged.get('support_ipsec') is not True:
            detail['no_explicit_ipsec']+=1
            continue
        if any(type(merged.get(k))!=bool for k in FEATURES):
            detail['unknown_flags']+=1
            continue
        try:
            values={name:int(str(merged[name])) for name in BOUNDS}
        except (ValueError, KeyError):
            detail['bad_numbers']+=1
            continue
        if any(not low<=values[name]<=high for name,(low,high) in BOUNDS.items()):
            detail['out_of_range']+=1
            continue
        pc,ps=values['secure_client_port'],values['secure_server_port']
        if len({pc,pc+10,ps,5060})!=4 or merged['need_transport_in_contact']:
            detail['unsupported_contact_or_ports']+=1
            continue
        # Unimplemented services (SMS over IMS, video, USSI, GRUU) are
        # audited separately. Do not advertise them just because stock does.
        if not merged['subscribe_for_reg']:
            detail['no_registration_events']+=1
            continue
        result[key]=values
        detail['selected']+=1
    return result,detail
