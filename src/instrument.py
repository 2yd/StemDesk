"""Surge XT instrument bridge and MIDI input."""
import os, struct, subprocess, tempfile
from pathlib import Path
import xml.etree.ElementTree as ET
import mido
import numpy as np
from audio import SR

ROOT=Path(__file__).resolve().parents[1]
BUNDLE=Path('/Library/Audio/Plug-Ins/CLAP/Surge XT.clap')
BINARY=ROOT/'.build/surge'
SOURCE=ROOT/'src/surge.cpp'

def build():
    if not BUNDLE.is_dir(): raise ValueError(f'Surge XT CLAP missing: {BUNDLE}')
    if BINARY.exists() and BINARY.stat().st_mtime_ns>=SOURCE.stat().st_mtime_ns: return
    BINARY.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=BINARY.parent) as tmp:
        out=Path(tmp)/'surge'
        subprocess.run(['clang++','-std=c++17','-O2',str(SOURCE),'-o',str(out)],check=True)
        os.replace(out,BINARY)

def patch(path, macros=None):
    data=path.read_bytes()
    if data[:4]!=b'CcnK' or data[60:64]!=b'sub3': raise ValueError(f'Expected Surge XT FXP: {path}')
    size=int.from_bytes(data[64:68],'little')
    xml=data[92:92+size]
    root=ET.fromstring(xml.rstrip(b'\0'))
    controls={e.get('label'):e for e in root.findall('customcontroller/entry') if e.get('label') not in ('-',None,'')}
    if macros:
        for name,value in macros.items():
            if name not in controls: raise ValueError(f'No macro {name} in {path.name}, available: {list(controls)}')
            controls[name].set('v',str(value))
        xml=ET.tostring(root,encoding='utf-8')
        data=data[:92]+xml+data[92+size:]
        data=data[:56]+struct.pack('>I',len(data)-60)+data[60:64]+struct.pack('<I',len(xml))+data[68:]
    return data,dict(name=root.find('meta').get('name'),macros={k:float(e.get('v')) for k,e in controls.items()})

def midi_notes(path,index=None):
    mid=mido.MidiFile(path)
    if mid.ticks_per_beat<=0: raise ValueError('Expected beat-based MIDI')
    events=[]
    for i,track in enumerate(mid.tracks):
        if index is not None and i!=index: continue
        tick=0
        held={}
        for msg in track:
            tick+=msg.time
            if msg.type not in ('note_on','note_off'):continue
            k=(msg.channel,msg.note)
            if msg.type=='note_on' and msg.velocity:
                held.setdefault(k,[]).append((tick,msg.velocity))
            elif held.get(k):
                a,v=held[k].pop(0)
                if tick>a:events.append([a/mid.ticks_per_beat,(tick-a)/mid.ticks_per_beat,msg.note,v/127])
    return sorted(events)

def synth(data,notes,n,bpm):
    build()
    lines=[]
    for start,dur,key,vel in notes:
        lines.append(f'{round(start*60*SR/bpm)} {max(1,round(dur*60*SR/bpm))} {key} {vel}\n')
    with tempfile.TemporaryDirectory() as tmp:
        path=Path(tmp)/'preset.fxp'
        path.write_bytes(data)
        r=subprocess.run([str(BINARY),str(BUNDLE),str(path),str(n),str(bpm)],
                         input=''.join(lines).encode(),capture_output=True,timeout=60+n/SR*4,cwd=tmp)
    if r.returncode or len(r.stdout)!=((n+63)//64)*512:
        raise ValueError(f'Surge worker {r.returncode}: '+r.stderr.decode(errors='replace')[-500:])
    x=np.frombuffer(r.stdout,dtype='<f4').reshape(-1,2,64).transpose(0,2,1).reshape(-1,2)[:n]
    if not np.isfinite(x).all() or abs(x).max()<1e-8: raise ValueError('Invalid or silent Surge render')
    return x
