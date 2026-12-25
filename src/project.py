"""Strict, data-only project format. No eval or embedded shell commands."""
import json, math, re
from pathlib import Path
import soundfile as sf
from instrument import patch,midi_notes
from audio import SR

def require(test,msg):
    if not test: raise ValueError(msg)

def num(v,lo,hi,name):
    require(type(v) in (float,int) and math.isfinite(v) and lo<=v<=hi,f'{name}: expected {lo}..{hi}, got {v!r}')

def auto(v,lo,hi,name):
    if not isinstance(v,list):return num(v,lo,hi,name)
    require(v,f'{name}: empty automation')
    prev=-1
    for beat,val in v:
        num(beat,0,1e6,'beat')
        require(beat>prev,f'{name}: automation beats must increase')
        num(val,lo,hi,name)
        prev=beat

def fields(obj,allowed):
    require(isinstance(obj,dict),'Expected object')
    extra=set(obj)-set(allowed.split())
    require(not extra,f'Unknown fields: {sorted(extra)}')

def asset(base,path):
    f=(base/path).resolve()
    require(f.is_file(),f'Missing asset: {f}')
    return f

def notes(base,t):
    items=t.get('notes') if 'notes' in t else midi_notes(asset(base,t['midi']),t.get('midi_track'))
    require(isinstance(items,list) and len(items)>0,'No MIDI notes')
    for b,d,k,v in items:
        num(b,0,1e6,'beat');num(d,.00001,1e6,'duration')
        require(type(k)==int,'Expected integer MIDI key')
        num(k,0,127,'key');num(v,.00001,1,'velocity')
    return items

DYN='threshold release attack ratio depth'
FX={'image':'hz low high','sweep':'hz q','hp':'hz','lp':'hz','bell':'hz q db','saturate':'drive trim','gain':'db','width':'amount',
    'compress':DYN,'duck':DYN+' key','delay':'beats feedback pingpong','room':'seconds'}
LIMITS={'low':(0,3),'high':(0,3),'hz':(10,22000),'q':(.05,30),'db':(-96,36),'amount':(0,3),'drive':(-24,36),'trim':(-96,24),
        'threshold':(-100,12),'release':(.1,5000),'attack':(.1,1000),'ratio':(1,100),
        'depth':(0,96),'beats':(.01,64),'feedback':(0,.98),'seconds':(.08,10)}

def validate(file,p):
    fields(p,'format bpm bars tail tracks buses master')
    require(p['format']==1,'Expected format 1')
    num(p['bpm'],20,400,'bpm');num(p['bars'],1,4096,'bars')
    require(type(p['bars'])==int,'bars must be integer')
    num(p.get('tail',0),0,30,'tail')
    length=round(SR*(p['bars']*240/p['bpm']+p.get('tail',0)))
    require(length<=SR*600,'Max 10 min per render')
    tracks=p['tracks'];buses=p.get('buses',{})
    require(isinstance(tracks,dict) and tracks,'Expected named tracks')
    require(isinstance(buses,dict) and not set(tracks)&set(buses),'Duplicate track/bus name')
    ids = [*tracks,*buses,'master']
    require(len(set(i.lower() for i in ids))==len(ids),'IDs must be unique regardless of case')
    for name in [*tracks,*buses]:
        require(re.fullmatch('[A-Za-z0-9][A-Za-z0-9_-]{0,55}',name) and name!='master',f'Invalid id: {name}')
    base=file.parent
    for name,c in {**tracks,**buses,'master':p.get('master',{})}.items():
        fields(c,'gain pan fx mute'+(' file stack patch midi midi_track notes start macros output sends' if name in tracks else ''))
        auto(c.get('gain',0),-120,36,'gain');auto(c.get('pan',0),-1,1,'pan')
        require(type(c.get('mute',False))==bool,'Expected boolean mute')
        for e in c.get('fx',[]):
            typ=e['type']
            require(typ in FX,f'Unsupported effect: {typ}')
            fields(e,'type wet '+FX[typ])
            auto(e.get('wet',1),0,1,'wet')
            if typ in ('lp','hp','bell','sweep','image'):require('hz' in e,'Missing hz')
            if typ=='duck':require(e['key'] in tracks,'Unknown sidechain')
            if 'pingpong' in e:require(type(e['pingpong'])==bool,'pingpong must be boolean')
            for k in set(e)&set(LIMITS):
                if typ=='sweep': auto(e[k],*( (40,20500) if k=='hz' else (.4,5) ),k)
                else: num(e[k],*LIMITS[k],k)
        if name not in tracks:continue
        num(c.get('start',0),0,p['bars']*4-1e-6,'start')
        require(c.get('output','master') in [*buses,'master'],'No such bus')
        for target,val in c.get('sends',{}).items():
            require(target in buses,'Unknown send bus');auto(val,-120,12,'send')
        if 'file' in c:
            require(not set(c)&{'stack','patch','midi','notes','midi_track','macros'},'Mixed audio and instrument fields')
            info=sf.info(str(asset(base,c['file'])))
            require(info.channels in (1,2) and info.frames>0 and info.duration<=660,'Invalid audio format or length')
        else:
            require(('midi' in c)!=('notes' in c),'Supply either notes or midi')
            if 'midi_track' in c: require('midi' in c and type(c['midi_track'])==int,'Expected MIDI track index')
            for k,val in c.get('macros',{}).items():num(val,0,1,k)
            if 'stack' in c:
                require(not set(c)&{'patch','macros'},'Stack replaces patch and macros')
                s=c['stack']
                fields(s,'voices harmonics seed attack decay sustain release glide bend drift spread')
                for attr,low,high in [('attack',.1,5000),('decay',1,10000),('release',.1,10000),('sustain',0,1),
                                      ('glide',0,500),('bend',-1200,1200),('drift',0,100)]:
                    if attr in s:num(s[attr],low,high,attr)
                auto(s.get('spread',1),0,3,'spread')
                require(type(s.get('seed',0))==int and s.get('seed',0)>=0,'Expected positive seed or zero')
                require(1<=len(s['voices'])<=32 and 1<=len(s['harmonics'])<=128,'Invalid stack size')
                for cents,gain,pan in s['voices']:
                    num(cents,-1200,1200,'cents');num(gain,0,2,'gain');num(pan,-1,1,'pan')
                for v in s['harmonics']:num(v,-2,2,'partial')
            else:
                patch(asset(base,c['patch']),c.get('macros'))
            for b,d,k,v in notes(base,c):
                require(b+c.get('start',0)<4*p['bars'] and (b+d+c.get('start',0))*60/p['bpm']<=length/SR+.00002,
                        f'{name}: note outside timeline at beat {b}')
    return length

def load(file):
    p=json.loads(file.read_text(encoding='utf-8'))
    return p,validate(file,p)
