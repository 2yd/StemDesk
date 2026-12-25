#!/usr/bin/env python3
"""StemDesk — file based, local, stereo offline workstation."""
import os, argparse, json, sys, tempfile, datetime as dt, difflib, re
from pathlib import Path
import numpy as np
import soundfile as sf
import audio
import instrument
from project import load,validate,require
from engine import render, freeze

def pretty(obj):
    return json.dumps(obj,ensure_ascii=False,allow_nan=False,indent=2)+'\n'

def commit(path,p):
    validate(path,p)
    with tempfile.NamedTemporaryFile(mode='w',dir=path.parent,delete=False) as f:
        f.write(pretty(p))
    os.replace(f.name,path)

def history(path):
    return path.parent/'.history'/path.name

def snapshot(path,p,tag):
    require(re.fullmatch('[a-zA-Z0-9_-]{1,50}',tag),'Expected ASCII tag')
    stamp=dt.datetime.now(dt.timezone.utc).strftime('%Y%m%dT%H%M%S.%fZ')
    dest=history(path)/(stamp+'-'+tag+'.json')
    dest.parent.mkdir(exist_ok=True,parents=True)
    with dest.open('x') as f:f.write(pretty(p))
    return dest.stem

def revision(path,name):
    require(name and Path(name).name==name,'Bad revision id')
    return json.loads((history(path)/(name+'.json')).read_text())

def generate(path,files,bpm,bars):
    require(not path.exists(),'Project already exists')
    path.parent.mkdir(parents=True,exist_ok=True)
    tracks={};longest=0
    for f in files:
        info=sf.info(str(f))
        longest=max(longest,info.duration)
        name=re.sub('[^a-zA-Z0-9_-]+','_',f.stem).strip('_-')[:46] or 'track'
        if name in tracks:name+='_'+str(len(tracks))
        require(name not in tracks,'Duplicate source name')
        tracks[name]=dict(file=os.path.relpath(f,path.parent),gain=0,pan=0,fx=[])
    if not bars:bars=max(1,int(np.ceil(longest*bpm/240-1e-5)))
    p=dict(format=1,bpm=bpm,bars=bars,tail=round(max(0,longest-bars*240/bpm),7),
           tracks=tracks,buses={},master={'gain':0,'fx':[]})
    commit(path,p)
    return dict(project=str(path),tracks=list(tracks),bars=bars)

def compare(old,new,dest):
    require(not dest.exists(),'A/B output exists')
    a,b=audio.read_audio(old),audio.read_audio(new)
    require(a.shape==b.shape,'A/B requires equal lengths')
    la,lb=audio.loudness(a),audio.loudness(b)
    require(la is not None and lb is not None,'Cannot match silence')
    target=min(la,lb)
    a*=audio.amp(target-la);b*=audio.amp(target-lb)
    both=np.concatenate([a,np.zeros((audio.SR//2,2),'f'),b])
    g=min(1.,audio.amp(-1)/audio.true_peak(both))
    dest.parent.mkdir(exist_ok=True,parents=True)
    sf.write(str(dest),both*g,audio.SR,subtype='PCM_24',format='WAV')
    return dict(path=str(dest),a_lufs=audio.loudness(a*g),b_lufs=audio.loudness(b*g),b_start=len(a)/audio.SR+.5)

def main():
    cli=argparse.ArgumentParser(prog='desk',description='StemDesk 0.2 · local 48 kHz offline mixer')
    sub=cli.add_subparsers(dest='task',required=True)
    sub.add_parser('doctor',help='Check audio environment and compile local Surge helper')
    for name in ('patch','analyze','check','show','history','save','restore','diff','set','render','freeze','init'):
        a=sub.add_parser(name)
        a.add_argument('file',type=Path)
        if name=='save':a.add_argument('label')
        if name in ('restore','diff'):a.add_argument('revision')
        if name=='set':
            a.add_argument('key',help='e.g. tracks.Lead.gain')
            a.add_argument('value',help='JSON value')
        if name=='init':
            a.add_argument('audio',nargs='+',type=Path)
            a.add_argument('--bpm',type=float,required=True)
            a.add_argument('--bars',type=int)
        if name=='freeze':a.add_argument('-o','--out',type=Path,required=True)
        if name=='render':
            a.add_argument('-o','--out',type=Path,required=True)
            a.add_argument('--solo',help='Comma-separated track IDs')
            a.add_argument('--loop',action='store_true')
            a.add_argument('--mix-only',action='store_true')
    ab=sub.add_parser('ab',help='Loudness matched A/B with a 0.5 second pause')
    ab.add_argument('a',type=Path);ab.add_argument('b',type=Path);ab.add_argument('-o',required=True,type=Path)
    args=cli.parse_args();task=args.task
    if task=='doctor':
        if instrument.BUNDLE.is_dir():instrument.build()
        return dict(version='0.2',python=sys.version.split()[0],sample_rate=audio.SR,
                    surge_clap=instrument.BUNDLE.is_dir(),helper=instrument.BINARY.is_file())
    if task=='ab':return compare(args.a,args.b,args.o)
    path=args.file.resolve()
    if task=='patch':return instrument.patch(path)[1]
    if task=='analyze':return audio.stats(audio.read_audio(path))
    if task=='init':return generate(path,args.audio,args.bpm,args.bars)
    if task=='freeze':return freeze(path,args.out.resolve())
    if task=='render':
        return render(path,args.out.resolve(),args.solo.split(',') if args.solo else None,args.loop,not args.mix_only)
    if task=='history':return dict(revisions=sorted(f.stem for f in history(path).glob('*.json')))
    if task=='restore':
        target=revision(path,args.revision)
        validate(path,target)
        backup=snapshot(path,json.loads(path.read_text()),'before_restore')
        commit(path,target)
        return dict(backup=backup,restored=args.revision)
    p,n=load(path)
    if task=='check':return dict(tracks=list(p['tracks']),buses=list(p.get('buses',{})),frames=n,bpm=p['bpm'])
    if task=='show':return p
    if task=='save':return dict(revision=snapshot(path,p,args.label))
    if task=='diff':
        old=revision(path,args.revision)
        return dict(changes=list(difflib.unified_diff(pretty(old).splitlines(),pretty(p).splitlines(),lineterm='')))
    if task=='set':
        value=json.loads(args.value)
        old=json.loads(pretty(p))
        obj=p
        parts=args.key.split('.')
        for field in parts[:-1]:obj=obj[int(field)] if isinstance(obj,list) else obj[field]
        obj[int(parts[-1]) if isinstance(obj,list) else parts[-1]]=value
        validate(path,p)
        rev=snapshot(path,old,'before_edit')
        commit(path,p)
        return dict(backup=rev,updated=args.key,value=value)

if __name__=='__main__':
    try:
        print(pretty(dict(ok=True,result=main())),end='')
    except Exception as e:
        print(json.dumps(dict(ok=False,error=f'{type(e).__name__}: {e}'),ensure_ascii=False),file=sys.stderr)
        sys.exit(1)
