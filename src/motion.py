"""Band-limited wavetable stacks and automated resonant filtering."""
import numpy as np
from scipy import signal
from audio import SR,curve

def lowpass(x,hz,q,bpm):
    # Two cascaded lowpasses. Carry both channel states across 1 ms control blocks.
    n=len(x)
    def control(v):
        z=curve(v,n,bpm)
        return z[::48,0] if isinstance(z,np.ndarray) else np.full((n+47)//48,z)
    w=2*np.pi/SR*control(hz)
    c=np.cos(w)
    b=(1-c[:,None])*np.array([.5,1,.5])
    for res in (.87,control(q)):
        a=np.sin(w)/(2*res)
        denom=np.column_stack((1+a,-2*c,1-a))
        zi=np.zeros((2,2))
        y=np.empty_like(x)
        for j,i in enumerate(range(0,n,48)):
            y[i:i+48],zi=signal.lfilter(b[j],denom[j],x[i:i+48],axis=0,zi=zi)
        x=y
    return x

def stack(cfg,seq,n,bpm):
    """A free-running LFO per voice. Slur only adjacent notes, preserving rests."""
    rng=np.random.default_rng(cfg.get('seed',0))
    voices=np.array(cfg['voices'],float)
    partials=np.array(cfg['harmonics'],float)
    y=np.zeros((n,2),'f')
    attack=cfg.get('attack',5)*.001
    decay=cfg.get('decay',120)*.001
    sustain=cfg.get('sustain',.82)
    release=cfg.get('release',65)*.001
    glide=cfg.get('glide',0)*.001
    bend=cfg.get('bend',0)
    drift=cfg.get('drift',2)
    spread=curve(cfg.get('spread',1),n,bpm)
    spb=60/bpm
    last=None
    size=4096
    tables={}
    phases=rng.random(len(voices))
    for beat,length,key,velocity in sorted(seq):
        start=round(beat*spb*SR)
        dur=length*spb
        stop=min(n,start+round((dur+release)*SR))
        t=np.arange(stop-start)/SR
        u=start/SR+t
        env=np.minimum(1,t/attack)*(sustain+(1-sustain)*np.exp(-np.maximum(0,t-attack)/decay))
        env*=np.clip(1-(t-dur)/release,0,1)**2
        pitch=bend*np.exp(-t/.011)
        if last and glide and 0<=beat-last[0]<.035/spb:
            pitch+=100*(last[1]-key)*np.maximum(0,1-t/glide)**2
        last=beat+length,key
        freq=440*2**((key-69)/12)
        s=spread if isinstance(spread,float) else spread[start:stop,0]
        out=y[start:stop]
        # Use the same lookup table for all notes with the same safe partial count.
        for j,(cents,gain,pan) in enumerate(voices):
            detune=cents*s+drift*np.sin((u*(.87+j*.19)+phases[j])*2*np.pi)
            hz=freq*np.exp2((pitch+detune)/1200)
            k=min(len(partials),int(.475*SR/hz.max()))
            if not k:continue
            if k not in tables:
                wave=np.fft.irfft(np.r_[0,-.5j*size*partials[:k]],n=size)
                tables[k]=np.r_[wave,wave[0]]
            phase=((np.cumsum(hz)/SR+rng.random())%1)*size
            idx=phase.astype(int)
            a=tables[k]
            z=a[idx]+(phase-idx)*(a[idx+1]-a[idx])
            out+=(z*env*gain*velocity)[:,None]*np.sqrt([1-pan,1+pan])
    return y
