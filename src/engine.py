"""Two-stage mixer. Sidechains always use the dry input, before solo/mute."""
import json, tempfile, shutil, os
from pathlib import Path
import numpy as np
import soundfile as sf
import audio as a
from project import load,asset,notes,require
from instrument import patch,synth

def source(base,t,n,bpm):
    at=round(t.get('start',0)*a.SR*60/bpm)
    if 'file' in t:
        x=a.read_audio(asset(base,t['file']))
        y=np.zeros((n,2),'f')
        y[at:at+len(x)]=x[:n-at]
        return y
    seq=[[b+t.get('start',0),d,k,v] for b,d,k,v in notes(base,t)]
    if 'stack' in t:
        from motion import stack
        return stack(t['stack'],seq,n,bpm)
    data,_=patch(asset(base,t['patch']),t.get('macros'))
    return synth(data,seq,n,bpm)

def render(file,folder,solo=None,loop=False,stems=True):
    p,n=load(file)
    bpm=p['bpm']
    barlen=round(a.SR*p['bars']*240/bpm)
    strips=p['tracks']
    buses=p.get('buses',{})
    chosen=set(solo or strips)
    require(chosen<=set(strips),'Unknown solo track')
    require(not folder.exists(),f'Choose a new output directory: {folder}')
    folder.parent.mkdir(parents=True,exist_ok=True)
    stage=Path(tempfile.mkdtemp(prefix='.desk-',dir=folder.parent))
    report=dict(bpm=bpm,bars=p['bars'],loop=loop,sample_rate=a.SR,tracks={},buses={},warnings=[])
    def cut(x):
        if not loop:return x
        y=x[:barlen].copy()
        for i in range(barlen,n,barlen):
            y[:min(barlen,n-i)]+=x[i:i+barlen]
        return y
    def write(kind,name,x):
        z=cut(x)
        report[kind][name]=a.stats(z)
        if report[kind][name]['peak_dbfs']<-100:report['warnings'].append(f'{name}: silent')
        if stems:sf.write(str(stage/kind/(name+'.wav')),z,a.SR,subtype='FLOAT')
    try:
        if stems:
            for group in ['tracks','buses']:(stage/group).mkdir()
        # Render sidechain sources once, even when they are muted.
        keys={e['key'] for cfg in [*strips.values(),*buses.values(),p.get('master',{})]
              for e in cfg.get('fx',[]) if e['type']=='duck'}
        cache={k:source(file.parent,strips[k],n,bpm) for k in keys}
        detectors={k:np.max(abs(x),axis=1) for k,x in cache.items()}
        sums={k:np.zeros((n,2),'f') for k in [*buses,'master']}
        for name,t in strips.items():
            if name not in chosen or t.get('mute'):continue
            x=cache.pop(name) if name in cache else source(file.parent,t,n,bpm)
            x=a.strip(x,t,bpm,detectors)
            write('tracks',name,x)
            sums[t.get('output','master')]+=x
            for target,gain in t.get('sends',{}).items():
                sums[target]+=x*a.amp(a.curve(gain,n,bpm))
        require(report['tracks'],'No enabled track')
        master=sums.pop('master')
        for name,b in buses.items():
            if b.get('mute'):continue
            y=a.strip(sums.pop(name),b,bpm,detectors)
            write('buses',name,y)
            master+=y
        cfg=p.get('master',{})
        require(not cfg.get('mute'),'Master muted')
        final=cut(a.strip(master,cfg,bpm,detectors))
        if not loop and p.get('tail',0)>0:
            fade=min(round(p['tail']*a.SR),round(.08*a.SR))
            if fade:final[-fade:]*=np.linspace(1,0,fade)[:,None]
        peak=a.true_peak(final)
        require(peak>1e-8,'Silent master')
        gain=min(1.,a.amp(-1.)/peak)
        final*=gain
        report['safety_gain_db']=round(a.db(gain),4)
        sf.write(str(stage/'mix.wav'),final,a.SR,subtype='PCM_24')
        report['mix']=a.stats(a.read_audio(stage/'mix.wav'))
        (stage/'report.json').write_text(json.dumps(report,indent=2,allow_nan=False))
        # Keep the render's configuration re-openable from its new location.
        for track in p['tracks'].values():
            for field in ('file','midi','patch'):
                if field in track:
                    track[field]=os.path.relpath(asset(file.parent,track[field]),folder)
        (stage/'settings.json').write_text(json.dumps(p,indent=2,ensure_ascii=False))
        require(not folder.exists(),'Output directory appeared during rendering')
        stage.rename(folder)
        return dict(path=str(folder/'mix.wav'),report=str(folder/'report.json'),**report)
    finally:
        if stage.exists():shutil.rmtree(stage)

def freeze(file,folder):
    """Export a self-contained audio copy. Fader, routing and FX stay editable."""
    p,n=load(file)
    require(not folder.exists(),'Choose a new freeze directory')
    folder.parent.mkdir(exist_ok=True,parents=True)
    stage=Path(tempfile.mkdtemp(prefix='.freeze-',dir=folder.parent))
    try:
        (stage/'audio').mkdir()
        for name,t in p['tracks'].items():
            data=source(file.parent,t,n,p['bpm'])
            rel='audio/'+name+'.wav'
            sf.write(str(stage/rel),data,a.SR,subtype='FLOAT')
            for k in ('midi','midi_track','patch','stack','notes','start','macros'):t.pop(k,None)
            t['file']=rel
        (stage/'frozen.json').write_text(json.dumps(p,indent=2,ensure_ascii=False)+'\n')
        load(stage/'frozen.json')
        require(not folder.exists(),'Destination appeared during freeze')
        stage.rename(folder)
        return dict(project=str(folder/'frozen.json'),tracks=list(p['tracks']))
    finally:
        if stage.exists():shutil.rmtree(stage)
